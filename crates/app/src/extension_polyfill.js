// Runs first in every page of an extension (not in websites): adds what WebKit does not have
// yet. `runtime.id` is the id in Tandom's catalog; an extension only gets what it needs, as
// they look at what is there to decide what to do.
{
    // Without it, Bitwarden's login stops halfway.
    for (const name of ['dispose', 'asyncDispose']) {
        if (!Symbol[name]) Object.defineProperty(Symbol, name, { value: Symbol('Symbol.' + name) });
    }

    // The last errors, to say why a popup stays empty (`extension_popup.js`).
    const errors = [];
    Object.defineProperty(globalThis, 'tandomErrors', { value: errors });
    const note = (...parts) => {
        const text = parts.map(part => part?.message ?? (typeof part === 'string' ? part : '')).filter(Boolean).join(' ').slice(0, 300);
        if (text && !errors.includes(text) && errors.push(text) > 3) errors.shift();
    };
    addEventListener('error', event => note(event.message));
    addEventListener('unhandledrejection', event => note(event.reason));
    const { error } = console;
    console.error = (...parts) => {
        note(...parts);
        error.apply(console, parts);
    };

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

    // Its popup asks for this permission while starting, and stays empty when that throws: WebKit
    // does not know the permission. It is never given.
    if (id === 'bitwarden') {
        const { permissions } = api;
        for (const name of ['contains', 'request']) {
            const own = permissions[name].bind(permissions);
            const no = answer(false);
            permissions[name] = (asked, ...rest) => (asked?.permissions?.includes('privacy') ? no(...rest) : own(asked, ...rest));
        }
        keep(api, permissions);
    }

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
