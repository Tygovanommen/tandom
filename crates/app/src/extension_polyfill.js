// Runs first in every page of an extension (not in websites): adds what WebKit does not have
// yet. `runtime.id` is the id in Tandom's catalog; an extension only gets what it needs, as
// they look at what is there to decide what to do.
{
    // Without it, Bitwarden's login stops halfway.
    for (const name of ['dispose', 'asyncDispose']) {
        if (!Symbol[name]) Object.defineProperty(Symbol, name, { value: Symbol('Symbol.' + name) });
    }

    const api = globalThis.browser;
    const id = api?.runtime?.id;
    const event = () => ({ addListener() {}, removeListener() {}, hasListener: () => false });
    // Answers a callback and a promise.
    const answer = value => (...args) => {
        const callback = args.at(-1);
        if (typeof callback === 'function') callback(value);
        return Promise.resolve(value);
    };
    // WebKit drops an object of its API that nothing holds on to, and what was added to it.
    const keep = (...objects) => Object.defineProperty(globalThis, Symbol('kept'), { value: objects });

    // Both stop while starting when one of these is missing.
    if (id === '1password') {
        const { runtime, webNavigation } = api;
        runtime.onUpdateAvailable ??= event();
        if (webNavigation) webNavigation.onCreatedNavigationTarget ??= event();
        api.notifications ??= { create: answer(''), clear: answer(false), onClicked: event(), onButtonClicked: event(), onClosed: event() };
        // whether the browser saves passwords itself: it does not
        api.privacy ??= { services: { passwordSavingEnabled: { get: answer({ value: false }), set: answer(), clear: answer() } } };
        keep(api, runtime, webNavigation);
    }
    if (id === 'proton-pass') {
        const { runtime } = api;
        runtime.onUpdateAvailable ??= event();
        keep(api, runtime);
        // It replaces these once it has started, to keep others off them. WebKit finds the
        // listeners through them, so no message would arrive any more.
        for (const name of ['browser', 'chrome']) {
            const own = globalThis[name];
            if (own) Object.defineProperty(globalThis, name, { get: () => own, set() {} });
        }
    }
}
