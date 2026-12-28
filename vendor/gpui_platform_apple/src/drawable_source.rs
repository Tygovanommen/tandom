//! Tandom: takes drawables from a `CAMetalLayer` without letting the main thread wait for them.
//!
//! `nextDrawable` blocks for up to a second while the window server holds on to all drawables. On
//! the main thread that freezes the whole app, so a thread per window asks instead. A drawable that
//! comes too late for its frame is kept for the next one.

use objc2::{Message, rc::Retained, rc::autoreleasepool, runtime::ProtocolObject};
use objc2_metal::MTLTexture;
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
use parking_lot::{Condvar, Mutex};
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

/// How long a frame waits for its drawable. A full pool normally frees one within a refresh
/// (17 ms at 60 Hz); longer than this is a stall.
const PATIENCE: Duration = Duration::from_millis(25);

type Drawable = Retained<ProtocolObject<dyn CAMetalDrawable>>;

pub(crate) enum NextDrawable {
    Ready(Drawable),
    /// None was free in time; ask again on a later tick.
    Late,
    /// The layer has none to give, for example because it has no size.
    Unavailable,
}

struct OnThread<T>(T);

// SAFETY: `CAMetalLayer::nextDrawable` may be called from any thread, and a drawable is used by one
// thread at a time: the one that takes it out of the mutex.
unsafe impl<T> Send for OnThread<T> {}

enum Slot<T> {
    Empty,
    /// The thread is asking.
    Asked,
    Answered(Option<T>),
}

struct Shared<T> {
    slot: Mutex<Slot<T>>,
    answered: Condvar,
}

enum Answer<T> {
    Ready(T),
    Late,
    Nothing,
}

impl<T> Shared<T> {
    fn new() -> Self {
        Self {
            slot: Mutex::new(Slot::Empty),
            answered: Condvar::new(),
        }
    }

    fn answer(&self, value: Option<T>) {
        *self.slot.lock() = Slot::Answered(value);
        self.answered.notify_one();
    }

    /// What was asked for, waiting at most `patience`. While an earlier question is still open this
    /// does not wait at all: that one was already waited for.
    fn take(
        &self,
        patience: Duration,
        still_fits: impl Fn(&T) -> bool,
        ask: impl FnOnce() -> bool,
    ) -> Answer<T> {
        let mut slot = self.slot.lock();
        match std::mem::replace(&mut *slot, Slot::Asked) {
            Slot::Asked => return Answer::Late,
            Slot::Answered(Some(value)) if still_fits(&value) => {
                *slot = Slot::Empty;
                return Answer::Ready(value);
            }
            // Dropping one of an old size gives it back to the layer.
            Slot::Answered(_) | Slot::Empty => {}
        }
        if !ask() {
            *slot = Slot::Empty;
            return Answer::Nothing;
        }
        let deadline = Instant::now() + patience;
        while matches!(*slot, Slot::Asked) {
            if self.answered.wait_until(&mut slot, deadline).timed_out() {
                break;
            }
        }
        if matches!(*slot, Slot::Asked) {
            return Answer::Late;
        }
        match std::mem::replace(&mut *slot, Slot::Empty) {
            Slot::Answered(Some(value)) => Answer::Ready(value),
            _ => Answer::Nothing,
        }
    }
}

struct Asker {
    shared: Arc<Shared<OnThread<Drawable>>>,
    /// Dropping this ends the thread.
    questions: mpsc::Sender<OnThread<Retained<CAMetalLayer>>>,
}

impl Asker {
    fn start() -> std::io::Result<Self> {
        let shared = Arc::new(Shared::new());
        let (questions, asked) = mpsc::channel::<OnThread<Retained<CAMetalLayer>>>();
        let answers = shared.clone();
        std::thread::Builder::new()
            .name("drawables".into())
            .spawn(move || {
                // The main thread waits for this one.
                // SAFETY: this only changes the priority of the calling thread.
                unsafe {
                    libc::pthread_set_qos_class_self_np(
                        libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                        0,
                    );
                }
                while let Ok(OnThread(layer)) = asked.recv() {
                    autoreleasepool(|_| answers.answer(layer.nextDrawable().map(OnThread)));
                }
            })?;
        Ok(Self { shared, questions })
    }
}

/// The drawables of one layer. The thread starts with the first frame.
#[derive(Default)]
pub(crate) struct DrawableSource(Option<Asker>);

impl DrawableSource {
    pub(crate) fn next(&mut self, layer: &CAMetalLayer) -> NextDrawable {
        if self.0.is_none() {
            match Asker::start() {
                Ok(asker) => self.0 = Some(asker),
                Err(error) => log::error!("starting the drawables thread: {error}"),
            }
        }
        let Some(asker) = &self.0 else {
            return match layer.nextDrawable() {
                Some(drawable) => NextDrawable::Ready(drawable),
                None => NextDrawable::Unavailable,
            };
        };
        let size = layer.drawableSize();
        let still_fits = |OnThread(drawable): &OnThread<Drawable>| {
            let texture = drawable.texture();
            texture.width() == size.width as usize && texture.height() == size.height as usize
        };
        let ask = || asker.questions.send(OnThread(layer.retain())).is_ok();
        match asker.shared.take(PATIENCE, still_fits, ask) {
            Answer::Ready(OnThread(drawable)) => NextDrawable::Ready(drawable),
            Answer::Late => NextDrawable::Late,
            Answer::Nothing => NextDrawable::Unavailable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(20);

    fn answer_after(shared: &Arc<Shared<u32>>, wait: Duration, value: Option<u32>) -> bool {
        let shared = shared.clone();
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            shared.answer(value);
        });
        true
    }

    #[test]
    fn an_answer_in_time_is_used() {
        let shared = Arc::new(Shared::new());
        let ask = || answer_after(&shared, Duration::ZERO, Some(1));
        assert!(matches!(shared.take(Duration::from_secs(5), |_| true, ask), Answer::Ready(1)));
        let ask = || answer_after(&shared, Duration::ZERO, None);
        assert!(matches!(shared.take(Duration::from_secs(5), |_| true, ask), Answer::Nothing));
    }

    #[test]
    fn a_late_answer_is_not_waited_for_and_kept_for_the_next_frame() {
        let shared = Arc::new(Shared::new());
        let began = Instant::now();
        assert!(matches!(shared.take(SHORT, |_| true, || true), Answer::Late));
        // Ticks while the question is open neither wait nor ask again.
        for _ in 0..100 {
            let again = shared.take(Duration::from_secs(5), |_| true, || panic!("asked twice"));
            assert!(matches!(again, Answer::Late));
        }
        assert!(began.elapsed() < Duration::from_secs(2));
        shared.answer(Some(7));
        assert!(matches!(shared.take(SHORT, |_| true, || panic!("had one")), Answer::Ready(7)));
    }

    #[test]
    fn a_late_answer_that_no_longer_fits_is_asked_again() {
        let shared = Arc::new(Shared::new());
        assert!(matches!(shared.take(SHORT, |_| true, || true), Answer::Late));
        shared.answer(Some(7));
        let ask = || answer_after(&shared, Duration::ZERO, Some(8));
        assert!(matches!(shared.take(Duration::from_secs(5), |old| *old == 8, ask), Answer::Ready(8)));
    }

    #[test]
    fn a_late_nothing_is_asked_again() {
        let shared = Arc::new(Shared::<u32>::new());
        assert!(matches!(shared.take(SHORT, |_| true, || true), Answer::Late));
        shared.answer(None);
        assert!(matches!(shared.take(SHORT, |_| true, || true), Answer::Late));
    }
}
