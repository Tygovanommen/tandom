//! Records the page of a browser tab as a small mp4, to show a change in a pull request.
//!
//! The pictures are WebKit's own snapshots of the page (30 a second), so macOS asks for no screen
//! recording permission and nothing but the page is in the video. What macOS draws in a window
//! of its own is not in it: the list of a `<select>`, an alert. The mouse pointer is drawn in, with
//! a circle where it clicks. An agent has no mouse: its pointer is made up, and goes to what the agent
//! clicks. While the page loads, a line runs along its top ([`loading`]).
//!
//! WebKit stops drawing a page that can not be seen: its tab is not shown, another window covers it, the app
//! is hidden. While that is so, the page is in a window of its own that is see-through, lets
//! clicks through and is on top of everything ([`Away`]), so WebKit goes on. It goes back as soon
//! as its place can be seen.
//!
//! The file stays small: a picture that is the same as the last one is not written, a page that
//! stands still is cut to [`STILL`], there is no sound, and [`BIT_RATE`] with [`LONGEST`] keeps it under the 10 MB GitHub takes on a free plan.

#![cfg(target_os = "macos")]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use block2::RcBlock;
use futures::channel::oneshot;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread as _, MainThreadMarker, MainThreadOnly, Message as _};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSImage, NSStatusWindowLevel, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowOcclusionState, NSWindowStyleMask,
};
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVFileTypeMPEG4, AVMediaTypeVideo, AVVideoAverageBitRateKey, AVVideoCodecKey,
    AVVideoCodecTypeH264, AVVideoCompressionPropertiesKey, AVVideoHeightKey, AVVideoMaxKeyFrameIntervalDurationKey, AVVideoProfileLevelH264HighAutoLevel,
    AVVideoProfileLevelKey, AVVideoWidthKey,
};
use objc2_core_foundation::{CFRetained, CFString, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{kCGColorSpaceSRGB, CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo};
use objc2_core_media::CMTime;
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA, CVPixelBuffer, CVPixelBufferGetBaseAddress,
    CVPixelBufferGetBytesPerRow, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSData, NSDictionary, NSError, NSNumber, NSRect, NSString, NSURL};
use objc2_web_kit::{WKSnapshotConfiguration, WKWebView};

use crate::keep_awake::KeepAwake;

/// How often a picture is taken.
pub const FRAME: Duration = Duration::from_millis(33);
/// A recording stops by itself after this long.
pub const LONGEST: Duration = Duration::from_secs(120);
/// Bits per second, on average. Text stays sharp with it, since most of a page stands still.
const BIT_RATE: i32 = 600_000;
/// The longest side of the video, in pixels.
const MAX_SIDE: f64 = 1280.;
/// How long the circle of a click is seen.
const CLICK_SHOWN: Duration = Duration::from_millis(500);
/// A page that does not change is shown this long at most: nobody watches an agent think.
const STILL: f64 = 1.;
/// The height of the line of a load, in points of a page of at most [`LINE_PAGE`] wide.
const LINE: f64 = 3.;
/// On a wider page the line grows along, so it is still seen where a pull request shows the video small.
const LINE_PAGE: f64 = 800.;
/// A load is shown this many seconds at least: a local page is there again before anyone sees it.
const LOAD_SHOWN: f64 = 0.6;
/// How long the full line of a finished load is seen, in seconds.
const LOADED_SHOWN: f64 = 0.25;
/// The time scale of the video: units per second.
const TIME_SCALE: i32 = 600;

/// The size of the video of a page of `width` by `height` points on a screen with `scale`
/// pixels a point: the page's own pixels, at most [`MAX_SIDE`]. H.264 wants even numbers.
fn video_size(width: f64, height: f64, scale: f64) -> (usize, usize) {
    let factor = scale.min(MAX_SIDE / width.max(height).max(1.));
    let even = |side: f64| ((side * factor / 2.).round() as usize * 2).max(2);
    (even(width), even(height))
}

/// Where a picture of `image` pixels goes in a video of `video` pixels: all of it, in the middle.
/// They differ when the tab was resized meanwhile.
fn fit(image: (f64, f64), video: (f64, f64)) -> CGRect {
    let factor = (video.0 / image.0.max(1.)).min(video.1 / image.1.max(1.));
    let (width, height) = (image.0 * factor, image.1 * factor);
    CGRect::new(CGPoint::new((video.0 - width) / 2., (video.1 - height) / 2.), CGSize::new(width, height))
}

/// A load of the page.
struct Load {
    started: Instant,
    ended: Option<Instant>,
}

/// How far the line is, 0 to 1, of a load that started `age` seconds ago and took `took` (`None`: it goes on); `None`
/// once it is not shown any more. It stands still after a second, so that a long load is cut as every wait is ([`STILL`]).
fn loading(age: f64, took: Option<f64>) -> Option<f64> {
    let end = took.map_or(f64::INFINITY, |took| took.max(LOAD_SHOWN));
    if age < end {
        Some(0.85 * (1. - (1. - age.clamp(0., 1.)).powi(2)))
    } else {
        (age < end + LOADED_SHOWN).then_some(1.)
    }
}

/// A picture of the page on its way to the video.
struct Frame {
    image: CFRetained<CGImage>,
    /// Seconds since the start.
    at: f64,
    /// The clicks to circle, as parts of the page's width and height from its top left.
    clicks: Vec<(f64, f64)>,
    /// Where the tip of the pointer is, the same way.
    pointer: Option<(f64, f64)>,
    /// How wide the page is, in points.
    points: f64,
    /// How far the line of a load is, 0 to 1.
    loading: Option<f64>,
}

/// What the pointer in the video follows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pointer {
    Mouse,
    Agent,
}

/// The pointer, in the colour of the app.
const POINTER: &[u8] = include_bytes!("../assets/video-pointer.svg");

/// The picture of the arrow, its size and where its tip is, in points from the top left.
struct Arrow {
    image: CFRetained<CGImage>,
    size: CGSize,
    tip: CGPoint,
}

// SAFETY: as for `Frame`.
unsafe impl Send for Arrow {}

impl Arrow {
    fn new() -> Option<Arrow> {
        let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(POINTER))?;
        let size = image.size();
        // twice the size, for a Retina screen
        let mut sharp = NSRect::new(CGPoint::new(0., 0.), CGSize::new(size.width * 2., size.height * 2.));
        // SAFETY: the rectangle lives through the call.
        let picture = unsafe { image.CGImageForProposedRect_context_hints(&mut sharp, None, None) }?;
        Some(Arrow { image: picture.into(), size, tip: CGPoint::new(12., 12.) })
    }
}

// SAFETY: a `CGImage` does not change once made and may be used from any thread.
unsafe impl Send for Frame {}

/// The see-through window the page is in while its own place can not be seen.
struct Away {
    window: Retained<NSWindow>,
}

impl Away {
    /// Moves `webview` out of its place.
    fn new(webview: &WKWebView) -> Away {
        let mtm = MainThreadMarker::from(webview);
        let frame = webview.frame();
        // On the main screen, where WebKit finds a display to draw for.
        let window_frame = NSRect::new(CGPoint::new(0., 0.), frame.size);
        // SAFETY: on the main thread; the window is kept until this is dropped, so it must not
        // release itself when it closes.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                window_frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setAlphaValue(0.);
        window.setHasShadow(false);
        window.setIgnoresMouseEvents(true);
        window.setLevel(NSStatusWindowLevel);
        window.setCanHide(false);
        window.setExcludedFromWindowsMenu(true);
        window.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::IgnoresCycle);
        // In front first: a window gives the keyboard to the first view it finds when it is shown,
        // and WebKit would then go to the first field of the page.
        window.orderFrontRegardless();
        if let Some(content) = window.contentView() {
            content.addSubview(webview);
        }
        Away { window }
    }
}

impl Drop for Away {
    fn drop(&mut self) {
        self.window.orderOut(None);
        self.window.close();
    }
}

/// A recording that is going on. Dropping it ends the video there.
pub struct Recorder {
    webview: Retained<WKWebView>,
    /// The view the page is in when it is in its tab. GPUI hides it while the tab is not shown.
    home: Retained<NSView>,
    away: Option<Away>,
    size: (usize, usize),
    started: Instant,
    pointer: Pointer,
    /// The agent's pointer: where it is, and where it goes.
    agent_at: (f64, f64),
    agent_to: (f64, f64),
    clicks: Vec<(Instant, f64, f64)>,
    load: Option<Load>,
    frames: mpsc::Sender<Frame>,
    /// WebKit is making a picture, or the last one is being written.
    busy: Arc<AtomicBool>,
    /// The video can not be written any more.
    broken: Arc<AtomicBool>,
    _awake: KeepAwake,
}

impl Recorder {
    /// Starts recording `webview` to `path`. The receiver gets the file once the recorder is dropped and
    /// the video is complete, or why there is none.
    pub fn start(webview: &WKWebView, path: PathBuf, pointer: Pointer) -> Result<(Recorder, oneshot::Receiver<Result<PathBuf, String>>), String> {
        // SAFETY: on the main thread, where views live.
        let home = unsafe { webview.superview() }.ok_or("The page is not shown.")?;
        // A tab that was not shown yet has no size: an agent works in one.
        let unseen = webview.bounds().size.width < 2.;
        if unseen {
            webview.setFrame(NSRect::new(CGPoint::new(0., 0.), CGSize::new(1280., 800.)));
        }
        let bounds = webview.bounds().size;
        let scale = webview.window().map_or(1., |window| window.backingScaleFactor());
        let size = video_size(bounds.width, bounds.height, scale);
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
        }
        let arrow = Arrow::new();

        let (frames, incoming) = mpsc::channel::<Frame>();
        let (done, result) = oneshot::channel();
        let (busy, broken) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let started = Instant::now();
        std::thread::Builder::new()
            .name("page-recorder".into())
            .spawn({
                let (busy, broken) = (busy.clone(), broken.clone());
                move || {
                    // Half a video never gets to the user's folder, also when Tandom quits meanwhile.
                    let draft = std::env::temp_dir().join(format!("tandom-{}-{}", std::process::id(), path.file_name().unwrap_or_default().to_string_lossy()));
                    let written = write_video(&draft, size, incoming, started, &busy, arrow).and_then(|()| keep(&draft, &path));
                    broken.store(true, Ordering::Relaxed);
                    std::fs::remove_file(&draft).ok();
                    done.send(written.map(|()| path)).ok();
                }
            })
            .map_err(|e| format!("Could not start recording: {e}"))?;
        let mut awake = KeepAwake::default();
        awake.set(true);
        // SAFETY: reading a property on the main thread.
        let load = unsafe { webview.isLoading() }.then_some(Load { started, ended: None });
        let recorder = Recorder { webview: Retained::from(webview), home, away: None, size, started, pointer, agent_at: (0.5, 0.5), agent_to: (0.5, 0.5), clicks: Vec::new(), load, frames, busy, broken, _awake: awake };
        Ok((recorder, result))
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Nothing more can be recorded: it took long enough, or the video could not be written.
    pub fn is_over(&self) -> bool {
        self.elapsed() >= LONGEST || self.broken.load(Ordering::Relaxed)
    }

    /// The page's tab is shown, wherever the page itself is now.
    pub fn home_shown(&self) -> bool {
        !self.home.isHiddenOrHasHiddenAncestor()
    }

    /// The user clicked the page, at this part of its width and height.
    pub fn clicked(&mut self, x: f64, y: f64) {
        self.clicks.push((Instant::now(), x, y));
    }

    /// The page starts to load: again, or another one.
    pub fn load_started(&mut self) {
        self.load = Some(Load { started: Instant::now(), ended: None });
    }

    /// The agent's pointer goes to this part of the page's width and height.
    pub fn point_at(&mut self, x: f64, y: f64) {
        self.agent_to = (x, y);
    }

    /// Where the pointer is now; `None` when it is not over the page.
    fn pointer_now(&mut self) -> Option<(f64, f64)> {
        if self.pointer == Pointer::Agent {
            // most of the way in a third of a second, slower at the end
            let step = |at: f64, to: f64| if (to - at).abs() < 0.001 { to } else { at + (to - at) * 0.3 };
            self.agent_at = (step(self.agent_at.0, self.agent_to.0), step(self.agent_at.1, self.agent_to.1));
            return Some(self.agent_at);
        }
        if self.away.is_some() {
            return None;
        }
        let at = self.webview.window()?.convertPointFromScreen(NSEvent::mouseLocation());
        let (at, size) = (self.webview.convertPoint_fromView(at, None), self.webview.bounds().size);
        let (x, y) = (at.x / size.width, at.y / size.height);
        let y = if self.webview.isFlipped() { y } else { 1. - y };
        ((0. ..1.).contains(&x) && (0. ..1.).contains(&y)).then_some((x, y))
    }

    /// Keeps the page where WebKit draws it, and takes the next picture. Says whether the page
    /// came back to its tab: it lost the keyboard on the way.
    pub fn tick(&mut self) -> bool {
        let seen = self.home_shown() && self.home.window().is_some_and(|window| window.occlusionState().contains(NSWindowOcclusionState::Visible));
        let came_back = match (seen, self.away.is_some()) {
            (false, false) => {
                self.away = Some(Away::new(&self.webview));
                false
            }
            (true, true) => {
                self.go_home();
                true
            }
            _ => false,
        };
        // SAFETY: reading a property on the main thread.
        if let Some(load) = self.load.as_mut().filter(|load| load.ended.is_none() && !unsafe { self.webview.isLoading() }) {
            load.ended = Some(Instant::now());
        }
        self.take_picture();
        came_back
    }

    fn go_home(&mut self) {
        if let Some(away) = self.away.take() {
            self.home.addSubview(&self.webview);
            drop(away);
        }
    }

    fn take_picture(&mut self) {
        // One at a time: a slow page gives fewer pictures, not a queue of them.
        if self.busy.swap(true, Ordering::Relaxed) {
            return;
        }
        self.clicks.retain(|(at, ..)| at.elapsed() < CLICK_SHOWN);
        let clicks: Vec<(f64, f64)> = self.clicks.iter().map(|(_, x, y)| (*x, *y)).collect();
        let (frames, busy, at) = (self.frames.clone(), self.busy.clone(), self.started.elapsed().as_secs_f64());
        let (pointer, points) = (self.pointer_now(), self.webview.bounds().size.width);
        let loading = self.load.as_ref().and_then(|load| loading(load.started.elapsed().as_secs_f64(), load.ended.map(|ended| (ended - load.started).as_secs_f64())));
        let clicks = Rc::new(Cell::new(clicks));
        let completion = RcBlock::new(move |image: *mut NSImage, _: *mut NSError| {
            // SAFETY: WebKit hands a valid image, or nil, for the duration of this call.
            let image = unsafe { image.as_ref() }.and_then(|image| unsafe { image.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) });
            let sent = image.is_some_and(|image| frames.send(Frame { image: image.into(), at, clicks: clicks.take(), pointer, points, loading }).is_ok());
            if !sent {
                busy.store(false, Ordering::Relaxed);
            }
        });
        let mtm = MainThreadMarker::from(&*self.webview);
        let scale = self.webview.window().map_or(1., |window| window.backingScaleFactor());
        // SAFETY: a live webview on the main thread and a fresh configuration; WebKit keeps the
        // block until it has run.
        unsafe {
            let configuration = WKSnapshotConfiguration::new(mtm);
            configuration.setAfterScreenUpdates(false);
            configuration.setSnapshotWidth(Some(&NSNumber::new_f64(self.size.0 as f64 / scale)));
            self.webview.takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &completion);
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.go_home();
    }
}

/// Puts the finished `draft` at `path`, which can be on another disk.
fn keep(draft: &Path, path: &Path) -> Result<(), String> {
    std::fs::rename(draft, path).or_else(|_| std::fs::copy(draft, path).map(drop)).map_err(|e| format!("Could not save the video as {}: {e}", path.display()))
}

/// What the video writer said is wrong.
fn writer_error(writer: &AVAssetWriter) -> String {
    // SAFETY: reading a property.
    match unsafe { writer.error() } {
        Some(error) => format!("The video could not be written: {}", error.localizedDescription()),
        None => "The video could not be written.".into(),
    }
}

/// Writes the pictures that come in to `path` until the sender is gone; `busy` is cleared after
/// each. Runs on a thread of its own.
fn write_video(path: &Path, (width, height): (usize, usize), frames: mpsc::Receiver<Frame>, started: Instant, busy: &AtomicBool, arrow: Option<Arrow>) -> Result<(), String> {
    let number = |value: usize| -> Retained<AnyObject> { NSNumber::new_usize(value).into() };
    let text = |value: &NSString| -> Retained<AnyObject> { value.retain().into() };
    fn key(name: &'static CFString) -> &'static NSString {
        name.as_ref()
    }
    let time = |seconds: f64| CMTime { value: (seconds * f64::from(TIME_SCALE)) as i64, timescale: TIME_SCALE, flags: objc2_core_media::CMTimeFlags::Valid, epoch: 0 };
    let missing = "This macOS can not write H.264 video.";
    // SAFETY: constants of the framework, and settings of the types it documents for each key.
    let (writer, input, adaptor) = unsafe {
        let compression = NSDictionary::<NSString, AnyObject>::from_retained_objects(
            &[
                AVVideoAverageBitRateKey.ok_or(missing)?,
                AVVideoMaxKeyFrameIntervalDurationKey.ok_or(missing)?,
                AVVideoProfileLevelKey.ok_or(missing)?,
            ],
            &[NSNumber::new_i32(BIT_RATE).into(), number(10), text(AVVideoProfileLevelH264HighAutoLevel.ok_or(missing)?)],
        );
        let settings = NSDictionary::<NSString, AnyObject>::from_retained_objects(
            &[
                AVVideoCodecKey.ok_or(missing)?,
                AVVideoWidthKey.ok_or(missing)?,
                AVVideoHeightKey.ok_or(missing)?,
                AVVideoCompressionPropertiesKey.ok_or(missing)?,
            ],
            &[text(AVVideoCodecTypeH264.ok_or(missing)?), number(width), number(height), compression.into()],
        );
        let pixels = NSDictionary::<NSString, AnyObject>::from_retained_objects(
            &[key(kCVPixelBufferPixelFormatTypeKey), key(kCVPixelBufferWidthKey), key(kCVPixelBufferHeightKey)],
            &[number(kCVPixelFormatType_32BGRA as usize), number(width), number(height)],
        );
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&url, AVFileTypeMPEG4.ok_or(missing)?).map_err(|e| e.localizedDescription().to_string())?;
        // Plays while it is still being downloaded.
        writer.setShouldOptimizeForNetworkUse(true);
        let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(AVMediaTypeVideo.ok_or(missing)?, Some(&settings));
        input.setExpectsMediaDataInRealTime(true);
        let adaptor = AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(&input, Some(&pixels));
        writer.addInput(&input);
        if !writer.startWriting() {
            return Err(writer_error(&writer));
        }
        writer.startSessionAtSourceTime(time(0.));
        (writer, input, adaptor)
    };

    let mut last: Option<(CFRetained<CVPixelBuffer>, Vec<u8>)> = None;
    // when the last picture was written: in the video, and in seconds since the start
    let (mut last_at, mut last_real) = (-1., 0.);
    for frame in frames {
        // SAFETY: the pool, the input and the buffers are only used on this thread.
        let ok = unsafe {
            let (buffer, bytes) = draw(&adaptor, &frame, arrow.as_ref(), (width, height)).ok_or("The video could not be written: no memory for a picture.")?;
            let same = last.as_ref().is_some_and(|(_, before)| *before == bytes);
            // the video starts at zero with whatever comes first
            let at = if last.is_none() { 0. } else { last_at + (frame.at - last_real).min(STILL) };
            if same || !input.isReadyForMoreMediaData() || time(at).value <= time(last_at).value {
                true
            } else {
                let ok = adaptor.appendPixelBuffer_withPresentationTime(&buffer, time(at));
                last = Some((buffer, bytes));
                (last_at, last_real) = (at, frame.at);
                ok
            }
        };
        busy.store(false, Ordering::Relaxed);
        if !ok {
            return Err(writer_error(&writer));
        }
    }

    let Some((buffer, _)) = last else {
        return Err("Nothing was recorded.".into());
    };
    let end = last_at + (started.elapsed().as_secs_f64() - last_real).clamp(FRAME.as_secs_f64() * 2., STILL);
    // SAFETY: as above. The last picture once more: a page that stood still at the end was not written since.
    unsafe {
        for _ in 0..50 {
            if input.isReadyForMoreMediaData() {
                adaptor.appendPixelBuffer_withPresentationTime(&buffer, time(end));
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        input.markAsFinished();
        let (sender, finished) = mpsc::channel();
        writer.finishWritingWithCompletionHandler(&RcBlock::new(move || {
            sender.send(()).ok();
        }));
        finished.recv_timeout(Duration::from_secs(30)).ok();
        match writer.status() {
            objc2_av_foundation::AVAssetWriterStatus::Completed => Ok(()),
            _ => Err(writer_error(&writer)),
        }
    }
}

/// The picture of `frame` with its clicks, as a buffer for the video, and its pixels.
///
/// # Safety
/// `adaptor` belongs to a writer that has started and is used on this thread only.
unsafe fn draw(adaptor: &AVAssetWriterInputPixelBufferAdaptor, frame: &Frame, arrow: Option<&Arrow>, (width, height): (usize, usize)) -> Option<(CFRetained<CVPixelBuffer>, Vec<u8>)> {
    let pool = adaptor.pixelBufferPool()?;
    let mut made: *mut CVPixelBuffer = std::ptr::null_mut();
    CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut made));
    let buffer = CFRetained::from_raw(std::ptr::NonNull::new(made)?);
    let flags = CVPixelBufferLockFlags(0);
    if CVPixelBufferLockBaseAddress(&buffer, flags) != 0 {
        return None;
    }
    let (base, row) = (CVPixelBufferGetBaseAddress(&buffer), CVPixelBufferGetBytesPerRow(&buffer));
    let colours = CGColorSpace::with_name(Some(kCGColorSpaceSRGB));
    let info = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
    let context = CGBitmapContextCreate(base, width, height, 8, row, colours.as_deref(), info);
    let bytes = context.as_deref().map(|context| {
        let context = Some(context);
        let video = (width as f64, height as f64);
        let size = (CGImage::width(Some(&frame.image)) as f64, CGImage::height(Some(&frame.image)) as f64);
        let page = fit(size, video);
        CGContext::set_rgb_fill_color(context, 1., 1., 1., 1.);
        CGContext::fill_rect(context, CGRect::new(CGPoint::new(0., 0.), CGSize::new(video.0, video.1)));
        CGContext::draw_image(context, page, Some(&frame.image));
        if let Some(done) = frame.loading {
            let points = frame.points.max(1.);
            let line = LINE * (points / LINE_PAGE).max(1.) * page.size.width / points;
            CGContext::set_rgb_fill_color(context, 0.886, 0.647, 0.227, 1.);
            CGContext::fill_rect(context, CGRect::new(CGPoint::new(page.origin.x, page.origin.y + page.size.height - line), CGSize::new(page.size.width * done, line)));
        }
        let radius = video.0.max(video.1) / 64.;
        for (x, y) in &frame.clicks {
            // measured from the bottom left here
            let centre = (page.origin.x + x * page.size.width, page.origin.y + (1. - y) * page.size.height);
            let circle = CGRect::new(CGPoint::new(centre.0 - radius, centre.1 - radius), CGSize::new(radius * 2., radius * 2.));
            CGContext::set_rgb_fill_color(context, 0.886, 0.647, 0.227, 0.3);
            CGContext::fill_ellipse_in_rect(context, circle);
            CGContext::set_rgb_stroke_color(context, 0.886, 0.647, 0.227, 1.);
            CGContext::set_line_width(context, radius / 6.);
            CGContext::stroke_ellipse_in_rect(context, circle);
        }
        if let (Some((x, y)), Some(arrow)) = (frame.pointer, arrow) {
            let point = page.size.width / frame.points.max(1.);
            let left = page.origin.x + x * page.size.width - arrow.tip.x * point;
            let top = page.origin.y + (1. - y) * page.size.height + arrow.tip.y * point;
            let size = CGSize::new(arrow.size.width * point, arrow.size.height * point);
            CGContext::draw_image(context, CGRect::new(CGPoint::new(left, top - size.height), size), Some(&arrow.image));
        }
        std::slice::from_raw_parts(base.cast::<u8>(), row * height).to_vec()
    });
    CVPixelBufferUnlockBaseAddress(&buffer, flags);
    Some((buffer, bytes?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_video_has_the_pages_pixels_up_to_a_limit() {
        assert_eq!(video_size(640., 400., 2.), (1280, 800));
        assert_eq!(video_size(1600., 1000., 2.), (1280, 800));
        assert_eq!(video_size(401., 301., 1.), (402, 302), "even");
        assert_eq!(video_size(500., 1000., 2.), (640, 1280), "a tall page too");
    }

    #[test]
    fn a_page_that_was_resized_is_shown_whole() {
        let all = fit((1280., 800.), (1280., 800.));
        assert_eq!((all.origin.x, all.origin.y, all.size.width, all.size.height), (0., 0., 1280., 800.));
        let narrow = fit((400., 800.), (1280., 800.));
        assert_eq!((narrow.origin.x, narrow.origin.y, narrow.size.width, narrow.size.height), (440., 0., 400., 800.));
    }

    #[test]
    fn a_load_is_seen_and_a_long_one_stands_still() {
        assert!(loading(0.3, Some(0.02)).is_some_and(|line| line < 1.), "a fast one is still shown");
        assert_eq!(loading(0.7, Some(0.02)), Some(1.));
        assert_eq!(loading(0.9, Some(0.02)), None);
        assert_eq!(loading(2., None), loading(9., None), "so the wait is cut");
        assert_eq!(loading(9.1, Some(9.)), Some(1.));
        assert_eq!(loading(9.3, Some(9.)), None);
    }

    /// A picture of one colour.
    fn picture(width: usize, height: usize, grey: f64) -> CFRetained<CGImage> {
        // SAFETY: a context that makes its own memory.
        unsafe {
            let colours = CGColorSpace::with_name(Some(kCGColorSpaceSRGB));
            let context = CGBitmapContextCreate(std::ptr::null_mut(), width, height, 8, 0, colours.as_deref(), CGImageAlphaInfo::PremultipliedFirst.0).unwrap();
            CGContext::set_rgb_fill_color(Some(&context), grey, grey, grey, 1.);
            CGContext::fill_rect(Some(&context), CGRect::new(CGPoint::new(0., 0.), CGSize::new(width as f64, height as f64)));
            objc2_core_graphics::CGBitmapContextCreateImage(Some(&context)).unwrap()
        }
    }

    #[test]
    fn pictures_become_a_video() {
        let dir = std::env::temp_dir().join(format!("tandom-recorder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.mp4");
        let (sender, frames) = mpsc::channel();
        for (ix, grey) in [0.2, 0.2, 0.8].into_iter().enumerate() {
            sender.send(Frame { image: picture(320, 200, grey), at: ix as f64 * 0.1, clicks: vec![(0.5, 0.5)], pointer: Some((0.5, 0.5)), points: 320., loading: Some(0.5) }).unwrap();
        }
        drop(sender);
        let busy = AtomicBool::new(true);
        write_video(&path, (320, 200), frames, Instant::now(), &busy, Some(Arrow::new().unwrap())).unwrap();
        assert!(!busy.load(Ordering::Relaxed));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[4..8], b"ftyp");
        // the index is in front, so it plays while it is downloaded
        let find = |name: &[u8]| bytes.windows(4).position(|w| w == name).unwrap();
        assert!(find(b"moov") < find(b"mdat"));

        let (sender, frames) = mpsc::channel::<Frame>();
        drop(sender);
        assert!(write_video(&dir.join("b.mp4"), (320, 200), frames, Instant::now(), &busy, None).is_err(), "nothing was recorded");
        std::fs::remove_dir_all(&dir).ok();
    }
}
