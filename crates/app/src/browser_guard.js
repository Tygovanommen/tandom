// Keeps agents off a page while a login is filled in (see `BrowserPanel::holds_a_login`). Runs in
// every frame, in a JavaScript world of its own: the page, and what an agent runs in it, can not
// reach this or change it. It dies with the page, and so does what it knows.
(function () {
    if (globalThis.tandomGuard) return;

    var SECRET = /passw|passphrase|passcode|(^|[^a-z])(pass|pwd)([^a-z]|$)/i;
    var MAX_DEPTH = 20;
    var id = Math.random().toString(36).slice(2);
    // fields that were a password field once: "show password" makes a text field of one
    var secrets = new WeakSet();
    // fields the user typed or pasted in
    var typed = new WeakSet();
    // the passwords an agent typed itself, so it knows them
    var agents = new Set();
    // an agent ran a script in this page
    var scripted = false;

    function tell(what) {
        try { webkit.messageHandlers.tandomGuard.postMessage(what); } catch (e) {}
    }

    function isSecret(el) {
        if (!el || el.localName !== 'input') return false;
        if (el.type === 'password') secrets.add(el);
        if (secrets.has(el)) return true;
        if (el.type !== 'text') return false;
        return /(current|new)-password/i.test(el.getAttribute('autocomplete') || '') || SECRET.test(el.name) || SECRET.test(el.id);
    }

    // The password fields in `root`, also those in shadow roots and in frames of the same site.
    function fields(root, found, depth) {
        if (!root || depth > MAX_DEPTH) return found;
        root.querySelectorAll('*').forEach(function (el) {
            if (isSecret(el)) found.push(el);
            if (el.shadowRoot) fields(el.shadowRoot, found, depth + 1);
            if (el.localName === 'iframe' || el.localName === 'frame') {
                var inner = null;
                try { inner = el.contentDocument; } catch (e) {}
                fields(inner, found, depth + 1);
            }
        });
        return found;
    }

    // the field an event is about, also in a shadow root
    function target(event) { return event.composedPath()[0]; }

    addEventListener('input', function (event) {
        var el = target(event);
        if (event.isTrusted && el && el.localName === 'input') typed.add(el);
    }, true);
    // The user goes to a password field. An agent's own clicks and keys are not trusted events.
    ['pointerdown', 'keyup'].forEach(function (type) {
        addEventListener(type, function (event) {
            if (event.isTrusted && isSecret(target(event))) tell('login');
        }, true);
    });
    // "show password" can come before anything asked for the fields
    new MutationObserver(function (changes) {
        changes.forEach(function (change) {
            if (/^password$/i.test(change.oldValue || '')) secrets.add(change.target);
        });
    }).observe(document, { subtree: true, attributes: true, attributeFilter: ['type'], attributeOldValue: true });
    // Tandom asks each frame by itself; one from the back/forward cache is there again
    addEventListener('pageshow', function (event) { if (event.persisted) tell('frame'); });
    tell('frame');

    globalThis.tandomGuard = {
        id: id,
        // Whether a password is filled in that no agent typed. `any`: also one that no user typed,
        // as a password manager may have filled it in.
        holds: function (any) {
            return fields(document, [], 0).some(function (el) {
                return el.value !== '' && !agents.has(el.value) && (any || typed.has(el));
            });
        },
        // An agent just typed `text`, in a page that held no login.
        agentTyped: function (text) {
            var before = Array.from(agents);
            fields(document, [], 0).forEach(function (el) {
                var own = text !== '' && el.value.endsWith(text) && (el.value === text || before.includes(el.value.slice(0, -text.length)));
                if (own || before.some(function (old) { return old.startsWith(el.value); })) agents.add(el.value);
            });
        },
        script: function () { scripted = true; },
        scripted: function () { return scripted; }
    };
})();
