// Tandom's browser tools (see app_tools.rs): reads the page and acts on it for the agent.
// Sent in front of every call, so it is there in any page, also one loaded before Tandom ran;
// a page that has it already keeps its own (with its element refs).
//
// Each tool is `window.__tandomAgent.run(name, args)` and answers an object: `{ text }` to show,
// `{ error }` when it could not, actions also `{ did, mark }` (the console's position before
// the action, for `after`).
(function () {
    var VERSION = 4;
    if (window.__tandomAgent && window.__tandomAgent.version === VERSION) return;

    var doc = Math.random().toString(36).slice(2);
    var refs = new Map(), ids = new WeakMap(), nextRef = 1;
    var MAX_LINES = 600, MAX_NODES = 20000, MAX_TEXT = 300, MAX_NAME = 120;

    function Failure(message) { this.message = message; }

    function refOf(el) {
        var id = ids.get(el);
        if (!id) {
            id = 'e' + nextRef++;
            ids.set(el, id);
            refs.set(id, new WeakRef(el));
        }
        return id;
    }

    function byRef(id) {
        var ref = refs.get(id);
        var el = ref && ref.deref();
        return el && el.isConnected ? el : null;
    }

    function pruneRefs() {
        refs.forEach(function (ref, id) {
            var el = ref.deref();
            if (!el || !el.isConnected) refs.delete(id);
        });
    }

    function clean(text, max) {
        text = String(text == null ? '' : text).replace(/\s+/g, ' ').trim();
        max = max || MAX_TEXT;
        return text.length > max ? text.slice(0, max - 1) + '…' : text;
    }

    function quote(text) { return JSON.stringify(text); }

    function show(value) {
        try {
            if (typeof value === 'string') return value;
            if (value instanceof Error) return value.name + ': ' + value.message;
            if (value instanceof Element) return short(value);
            return JSON.stringify(value);
        } catch (e) {
            return String(value);
        }
    }

    // --- what an element is ------------------------------------------------------------------

    var INTERACTIVE = {
        link: 1, button: 1, checkbox: 1, radio: 1, 'switch': 1, tab: 1, menuitem: 1, menuitemcheckbox: 1, menuitemradio: 1,
        option: 1, combobox: 1, listbox: 1, textbox: 1, searchbox: 1, slider: 1, spinbutton: 1, treeitem: 1,
        'file input': 1, 'color input': 1
    };
    var CONTAINERS = {
        navigation: 1, main: 1, form: 1, list: 1, table: 1, dialog: 1, alertdialog: 1, alert: 1, status: 1,
        complementary: 1, header: 1, footer: 1, menu: 1, menubar: 1, tablist: 1, tabpanel: 1, toolbar: 1, region: 1
    };
    var SKIP = { SCRIPT: 1, STYLE: 1, NOSCRIPT: 1, TEMPLATE: 1, HEAD: 1, META: 1, LINK: 1, TITLE: 1 };
    var INPUT_ROLES = {
        checkbox: 'checkbox', radio: 'radio', range: 'slider', number: 'spinbutton', submit: 'button', button: 'button',
        reset: 'button', image: 'button', search: 'searchbox', file: 'file input', color: 'color input'
    };

    function roleOf(el) {
        var explicit = (el.getAttribute('role') || '').trim().split(/\s+/)[0];
        if (explicit && explicit !== 'presentation' && explicit !== 'none' && explicit !== 'generic') return explicit;
        switch (el.localName) {
            case 'a': return el.hasAttribute('href') ? 'link' : null;
            case 'button': case 'summary': return 'button';
            case 'select': return el.multiple || el.size > 1 ? 'listbox' : 'combobox';
            case 'textarea': return 'textbox';
            case 'input':
                var type = (el.getAttribute('type') || 'text').toLowerCase();
                if (type === 'hidden') return null;
                return INPUT_ROLES[type] || 'textbox';
            case 'h1': case 'h2': case 'h3': case 'h4': case 'h5': case 'h6': return 'heading';
            case 'img': return 'img';
            case 'dialog': return 'dialog';
            case 'nav': return 'navigation';
            case 'main': return 'main';
            case 'form': return 'form';
            case 'ul': case 'ol': return 'list';
            case 'table': return 'table';
            case 'aside': return 'complementary';
            case 'header': return 'header';
            case 'footer': return 'footer';
        }
        if (el.isContentEditable && !(el.parentElement && el.parentElement.isContentEditable)) return 'textbox';
        return null;
    }

    function textOf(el) { return el.innerText != null ? el.innerText : el.textContent; }

    function nameOf(el, role) {
        var by = el.getAttribute('aria-labelledby');
        if (by) {
            var named = clean(by.split(/\s+/).map(function (id) {
                var n = document.getElementById(id);
                return n ? textOf(n) : '';
            }).join(' '), MAX_NAME);
            if (named) return named;
        }
        var label = el.getAttribute('aria-label');
        if (label && label.trim()) return clean(label, MAX_NAME);
        var tag = el.localName;
        if (tag === 'input' || tag === 'select' || tag === 'textarea') {
            if (el.labels && el.labels.length) {
                var text = clean(Array.prototype.map.call(el.labels, textOf).join(' '), MAX_NAME);
                if (text) return text;
            }
            if (tag === 'input' && /^(submit|button|reset)$/i.test(el.type)) return clean(el.value || (el.type === 'submit' ? 'Submit' : ''), MAX_NAME);
            if (tag === 'input' && el.type === 'image') return clean(el.alt || el.value, MAX_NAME);
            return clean(el.placeholder || el.title || '', MAX_NAME);
        }
        if (tag === 'img') return clean(el.alt || el.title || '', MAX_NAME);
        if (role === 'textbox') return clean(el.title || el.getAttribute('placeholder') || el.getAttribute('data-placeholder') || '', MAX_NAME);
        var own = clean(textOf(el), MAX_NAME);
        if (own) return own;
        // an icon button: the picture's own name
        var inner = el.querySelector('img[alt], [aria-label], svg title');
        if (inner) return clean(inner.getAttribute('alt') || inner.getAttribute('aria-label') || inner.textContent, MAX_NAME);
        return clean(el.title || '', MAX_NAME);
    }

    function isVisible(el) {
        if (!el.getClientRects().length) return false;
        if (el.checkVisibility) return el.checkVisibility({ visibilityProperty: true });
        var style = getComputedStyle(el);
        return style.visibility !== 'hidden' && style.display !== 'none';
    }

    function editable(el) {
        if (!el) return false;
        if (el.localName === 'textarea') return true;
        if (el.localName === 'input') return roleOf(el) === 'textbox' || roleOf(el) === 'searchbox' || roleOf(el) === 'spinbutton';
        return !!el.isContentEditable;
    }

    function shortUrl(href) {
        try {
            var url = new URL(href, location.href);
            if (url.origin === location.origin) return url.pathname + url.search + url.hash;
            return url.href;
        } catch (e) {
            return href;
        }
    }

    // `button "Sign in"`, or `div.overlay` for an element without a role
    function short(el) {
        if (!el || el.nodeType !== 1) return 'nothing';
        var role = roleOf(el);
        var name = role ? nameOf(el, role) : '';
        if (role) return role + (name ? ' ' + quote(name) : '') + (ids.has(el) ? ' [' + ids.get(el) + ']' : '');
        var cls = typeof el.className === 'string' ? el.className.trim().split(/\s+/).slice(0, 2).filter(Boolean) : [];
        return el.localName + (el.id ? '#' + el.id : '') + (cls.length ? '.' + cls.join('.') : '');
    }

    function describe(el, role) {
        var line = role;
        var name = nameOf(el, role);
        if (name) line += ' ' + quote(name);
        line += ' [' + refOf(el) + ']';
        var states = [];
        var tag = el.localName;
        if (el.disabled || el.getAttribute('aria-disabled') === 'true') states.push('disabled');
        if (role === 'checkbox' || role === 'radio' || role === 'switch' || role === 'menuitemcheckbox' || role === 'menuitemradio') {
            var checked = tag === 'input' ? el.checked : el.getAttribute('aria-checked') === 'true';
            states.push(checked ? 'checked' : 'unchecked');
        }
        var expanded = el.getAttribute('aria-expanded');
        if (expanded) states.push(expanded === 'true' ? 'expanded' : 'collapsed');
        if (el.getAttribute('aria-selected') === 'true') states.push('selected');
        if (el.getAttribute('aria-pressed') === 'true') states.push('pressed');
        if (el.getAttribute('aria-current') && el.getAttribute('aria-current') !== 'false') states.push('current');
        if (tag === 'input' || tag === 'textarea') {
            var type = (el.getAttribute('type') || 'text').toLowerCase();
            if (role === 'textbox' && type !== 'text' && tag === 'input') states.push(type);
            if (role === 'textbox' || role === 'searchbox' || role === 'spinbutton' || role === 'slider') {
                states.push(type === 'password' ? (el.value ? 'value: ••••' : 'empty') : el.value ? 'value: ' + quote(clean(el.value, 200)) : 'empty');
            }
            if (type === 'file') states.push(el.files && el.files.length ? el.files.length + ' file(s) chosen' : 'no file chosen');
            if (el.required) states.push('required');
            if (el.readOnly) states.push('read-only');
        } else if (role === 'textbox' && el.isContentEditable) {
            var content = clean(textOf(el), 200);
            states.push(content ? 'value: ' + quote(content) : 'empty');
        }
        var invalid = el.getAttribute('aria-invalid') === 'true';
        try { invalid = invalid || el.matches(':user-invalid'); } catch (e) {}
        if (invalid) states.push('invalid' + (el.validationMessage ? ': ' + el.validationMessage : ''));
        if (tag === 'select') {
            var chosen = Array.prototype.filter.call(el.options, function (o) { return o.selected; }).map(function (o) { return clean(o.text, 60); });
            states.push('chosen: ' + (chosen.length ? chosen.map(quote).join(', ') : 'nothing'));
            var options = Array.prototype.slice.call(el.options, 0, 20).map(function (o) { return quote(clean(o.text, 40)); });
            states.push('options: ' + options.join(', ') + (el.options.length > 20 ? ', … (' + el.options.length + ')' : ''));
        }
        if (el === document.activeElement) states.push('focused');
        if (states.length) line += ' (' + states.join(', ') + ')';
        if (role === 'link' && el.getAttribute('href')) line += ' → ' + shortUrl(el.getAttribute('href'));
        return line;
    }

    var INTERACTIVE_SELECTOR = 'a[href], button, input:not([type=hidden]), select, textarea, summary, [contenteditable=""], [contenteditable=true], [role=button], [role=link], [role=checkbox], [role=tab], [role=menuitem], [role=option], [role=switch], [role=radio], [role=combobox], [role=textbox]';

    // An element a framework made clickable: the outermost one with a pointer cursor, which
    // holds no link, button or field of its own.
    function clickable(el, style) {
        if (el.localName === 'label' || el.localName === 'body' || el.localName === 'html') return false;
        if (!(style.cursor === 'pointer' || el.hasAttribute('onclick'))) return false;
        var parent = el.parentElement;
        if (parent && getComputedStyle(parent).cursor === 'pointer' && !el.hasAttribute('onclick')) return false;
        return !el.querySelector(INTERACTIVE_SELECTOR);
    }

    // --- the page as text --------------------------------------------------------------------

    function snapshot(args) {
        pruneRefs();
        var root = document.body || document.documentElement;
        if (args.selector) {
            try { root = document.querySelector(args.selector); } catch (e) { throw new Failure('Not a valid CSS selector: ' + args.selector); }
            if (!root) throw new Failure('Nothing on the page matches ' + args.selector + '.');
        }
        var lines = [], pending = '', nodes = 0, cut = false;

        function push(depth, text) {
            if (lines.length >= MAX_LINES) { cut = true; return; }
            lines.push(new Array(depth + 1).join('  ') + '- ' + text);
        }
        function flush(depth) {
            var text = clean(pending, MAX_TEXT);
            pending = '';
            if (text) push(depth, 'text: ' + quote(text));
        }
        // `quiet`: leave the text out (it is said already); `hidden`: under visibility:hidden
        function kids(node, depth, quiet, hidden) {
            var list = node.shadowRoot ? node.shadowRoot.childNodes : node.localName === 'slot' ? node.assignedNodes({ flatten: true }) : node.childNodes;
            if (node.localName === 'slot' && !list.length) list = node.childNodes;
            for (var i = 0; i < list.length && !cut; i++) {
                var child = list[i];
                if (child.nodeType === 3) {
                    if (!quiet) pending += child.data;
                } else if (child.nodeType === 1) {
                    if (++nodes > MAX_NODES) { cut = true; return; }
                    visit(child, depth, quiet, hidden);
                }
            }
        }
        function visit(el, depth, quiet, hidden) {
            if (SKIP[el.tagName] || el.getAttribute('aria-hidden') === 'true') return;
            var style = getComputedStyle(el);
            if (style.display === 'none') return;
            // a child may be visibility:visible again under a hidden parent
            hidden = style.visibility === 'hidden' || style.visibility === 'collapse';
            quiet = quiet || hidden;
            var tag = el.localName;
            if (tag === 'br') { pending += ' '; return; }
            if (tag === 'iframe' || tag === 'frame') {
                flush(depth);
                var inner = null;
                try { inner = el.contentDocument; } catch (e) {}
                var what = quote(clean(el.title || el.getAttribute('src') || '', 100));
                if (inner && inner.body) {
                    push(depth, 'iframe ' + what + ':');
                    kids(inner.body, depth + 1, quiet, hidden);
                    flush(depth + 1);
                } else {
                    push(depth, 'iframe ' + what + ' (another site: not readable)');
                }
                return;
            }
            if (tag === 'svg') {
                var label = el.getAttribute('aria-label');
                if (label && !hidden) { flush(depth); push(depth, 'img ' + quote(clean(label, MAX_NAME))); }
                return;
            }
            var role = roleOf(el);
            var shown = !hidden && el.getClientRects().length > 0;
            if (role && INTERACTIVE[role]) {
                if (shown) { flush(depth); push(depth, describe(el, role)); }
                return;
            }
            if (role === 'img') {
                var alt = shown ? nameOf(el, role) : '';
                if (alt) { flush(depth); push(depth, 'img ' + quote(alt)); }
                if (tag === 'img') return;
            }
            if (role === 'heading') {
                if (shown) {
                    flush(depth);
                    var level = /^h\d$/.test(tag) ? tag.slice(1) : el.getAttribute('aria-level') || '';
                    push(depth, 'heading ' + quote(nameOf(el, role)) + (level ? ' (h' + level + ')' : ''));
                }
                // its links and buttons, without its text again
                kids(el, depth + 1, true, hidden);
                return;
            }
            if (shown && clickable(el, style)) {
                flush(depth);
                push(depth, describe(el, 'clickable'));
                return;
            }
            if (tag === 'tr' && shown && !el.querySelector(INTERACTIVE_SELECTOR)) {
                flush(depth);
                var cells = Array.prototype.map.call(el.cells, function (cell) { return clean(textOf(cell), 80); });
                if (cells.some(Boolean)) push(depth, 'row: ' + cells.join(' | '));
                return;
            }
            // a label's text is its field's name already
            if (tag === 'label' && el.control && el.control.getClientRects().length) quiet = true;
            var block = !/^inline/.test(style.display) && style.display !== 'contents';
            if (block) flush(depth);
            if (role && CONTAINERS[role] && shown) {
                var at = lines.length;
                var named = el.getAttribute('aria-label') || '';
                push(depth, role + (named ? ' ' + quote(clean(named, MAX_NAME)) : '') + ':');
                var before = lines.length;
                kids(el, depth + 1, quiet, hidden);
                flush(depth + 1);
                if (lines.length === before && !cut) lines.splice(at, 1);
                return;
            }
            kids(el, depth, quiet, hidden);
            if (block) flush(depth);
        }

        if (args.selector) {
            visit(root, 0, false, false);
        } else {
            kids(root, 0, false, false);
        }
        flush(0);
        var head = status();
        var body = lines.length ? lines.join('\n') : '(nothing visible on the page)';
        if (cut) body += '\n… (the page goes on: give a selector to read a part of it)';
        return { text: head + '\n\n' + body };
    }

    // --- the console -------------------------------------------------------------------------

    function kept(clear) {
        return window.__tandomLog ? window.__tandomLog(clear) : null;
    }

    function counts() {
        var log = kept(false);
        if (!log) return null;
        var errors = 0, warnings = 0, failed = 0;
        log.entries.forEach(function (entry) {
            if (entry.kind === 'error') errors += entry.count;
            else if (entry.kind === 'warn') warnings += entry.count;
            else if (entry.kind === 'network') failed += entry.count;
        });
        return { errors: errors, warnings: warnings, failed: failed };
    }

    function plural(n, word) { return n + ' ' + word + (n === 1 ? '' : 's'); }

    function status() {
        var lines = ['URL: ' + location.href];
        if (document.title) lines.push('Title: ' + quote(document.title));
        var scroller = document.scrollingElement || document.documentElement;
        var view = 'In view: ' + innerWidth + ' × ' + innerHeight + ' px';
        if (scroller.scrollHeight > innerHeight + 1) view += ', scrolled to ' + Math.round(scrollY) + ' of ' + scroller.scrollHeight;
        lines.push(view);
        var c = counts();
        if (!c) lines.push('Console: not readable on this page');
        else if (c.errors || c.warnings || c.failed) lines.push('Console: ' + [plural(c.errors, 'error'), plural(c.warnings, 'warning'), plural(c.failed, 'failed request')].join(', ') + ' since the page loaded (browser_console lists them)');
        else lines.push('Console: no errors, warnings or failed requests');
        return lines.join('\n');
    }

    function entryLines(entries) {
        return entries.map(function (entry) {
            var times = entry.count > 1 ? '  (×' + entry.count + ')' : '';
            return entry.at + ' ' + (entry.kind + '       ').slice(0, 7) + ' ' + String(entry.text).replace(/\s+$/, '') + times;
        }).join('\n');
    }

    function consoleText(args) {
        var log = kept(!!args.clear);
        if (!log) return { text: 'The console of this page could not be read (it ran no script of Tandom\'s: a PDF, or an error page).' };
        var entries = log.entries;
        if (args.errors_only) entries = entries.filter(function (e) { return e.kind === 'error' || e.kind === 'warn' || e.kind === 'network'; });
        if (!entries.length) return { text: 'Nothing ' + (args.errors_only ? 'went wrong' : 'was logged and no request failed') + ' since the page loaded (or since the list was last emptied).' };
        var text = entries.length + (entries.length === 1 ? ' entry' : ' entries') + ', oldest first';
        if (log.dropped) text += ' (' + log.dropped + ' older ones are not kept)';
        text += ':\n\n' + entryLines(entries);
        if (args.clear) text += '\n\n(The list is empty now.)';
        return { text: text };
    }

    // --- the requests ------------------------------------------------------------------------

    function network(args) {
        var log = window.__tandomRequests ? window.__tandomRequests(!!args.clear) : null;
        if (!log) return { text: 'The requests of this page could not be read (it ran no script of Tandom\'s: a PDF, or an error page).' };
        function answer(r) {
            if (r.status) return r.status + (r.statusText ? ' ' + r.statusText : '');
            return r.failed ? 'failed: ' + r.failed : 'no answer yet';
        }
        function line(r) {
            return '#' + r.id + ' ' + r.at + ' ' + r.method + ' ' + clean(r.url, 500) + ' → ' + answer(r)
                + (r.ms == null ? '' : ', ' + r.ms + ' ms') + (r.type ? ', ' + r.type : '');
        }
        if (args.id != null) {
            var found = log.entries.filter(function (r) { return r.id === Number(args.id); })[0];
            if (!found) return { error: 'There is no request #' + args.id + ' (any more). browser_network without id lists them.' };
            return { text: line(found) + '\n\nSent:\n' + (found.sent || '(nothing)') + '\n\nGot:\n' + (found.got || '(nothing)') };
        }
        var want = String(args.filter || '').toLowerCase();
        var entries = log.entries.filter(function (r) {
            return (!want || (r.method + ' ' + r.url).toLowerCase().indexOf(want) >= 0) && (!args.failed_only || r.failed || r.status >= 400);
        });
        var text;
        if (!entries.length) {
            text = log.entries.length ? 'None of the ' + plural(log.entries.length, 'request') + ' match.' : 'The page made no fetch or XMLHttpRequest calls since it loaded (or since the list was last emptied).';
        } else {
            text = plural(entries.length, 'request') + ', oldest first' + (log.dropped ? ' (' + log.dropped + ' older ones are not kept)' : '') + ':\n\n' + entries.map(line).join('\n');
        }
        return { text: text + (args.clear ? '\n\n(The list is empty now.)' : '') };
    }

    function mark() {
        var log = kept(false);
        return { doc: doc, seq: log ? log.seq : 0, url: location.href };
    }

    // after an action: where the page is, and what the console got meanwhile
    function after(args) {
        var before = args.mark || {};
        var lines = [];
        if (before.url && before.url !== location.href) lines.push('The page is now ' + location.href + (document.title ? ' (' + quote(document.title) + ')' : '') + '.');
        else lines.push('Still on ' + location.href + '.');
        var log = kept(false);
        if (log) {
            var same = before.doc === doc;
            var fresh = log.entries.filter(function (entry) { return !same || entry.seq > before.seq; });
            if (fresh.length) {
                var shown = fresh.slice(-30);
                lines.push('New in the console' + (same ? '' : ' of this page') + ':\n' + entryLines(shown) + (fresh.length > shown.length ? '\n(and ' + (fresh.length - shown.length) + ' more before these)' : ''));
            }
        }
        return { text: lines.join('\n') };
    }

    // --- finding an element ------------------------------------------------------------------

    function resolve(args, optional) {
        if (args.ref) {
            var id = String(args.ref).replace(/^\[|\]$/g, '');
            var el = byRef(id);
            if (!el) throw new Failure('There is no element ' + id + ' on the page (any more). Take a new browser_snapshot.');
            return el;
        }
        if (args.selector) {
            var found;
            try { found = document.querySelector(args.selector); } catch (e) { throw new Failure('Not a valid CSS selector: ' + args.selector); }
            if (!found) throw new Failure('Nothing on the page matches ' + args.selector + '.');
            return found;
        }
        if (args.name) return byName(args.name);
        if (optional) return null;
        throw new Failure('Say which element: ref, selector or name.');
    }

    function byName(name) {
        var want = clean(name, 1000).toLowerCase();
        var exact = [], partial = [];
        var all = document.querySelectorAll(INTERACTIVE_SELECTOR + ', label, [onclick], [tabindex], [aria-label]');
        for (var i = 0; i < all.length; i++) {
            var el = all[i];
            if (!isVisible(el)) continue;
            var got = nameOf(el, roleOf(el)).toLowerCase();
            if (got === want) exact.push(el);
            else if (got.indexOf(want) >= 0) partial.push(el);
        }
        // a control before the label or wrapper that has the same name
        function control(list) {
            return list.filter(function (el) { return INTERACTIVE[roleOf(el)]; })[0] || list[0];
        }
        var pick = control(exact) || control(partial);
        if (pick) return pick;
        // any element showing just that text, the innermost; then what makes it clickable
        var walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
        var best = null;
        for (var node = walker.nextNode(); node; node = walker.nextNode()) {
            if (SKIP[node.tagName]) continue;
            if (clean(textOf(node), 1000).toLowerCase() === want && isVisible(node)) best = node;
        }
        if (best) return best;
        throw new Failure('Nothing called ' + quote(name) + ' is on the page. Take a browser_snapshot to see what is there.');
    }

    function reveal(el) {
        el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    }

    // --- acting ------------------------------------------------------------------------------

    function mouse(type, target, x, y, detail, buttons) {
        var init = {
            bubbles: true, cancelable: true, composed: true, view: window, clientX: x, clientY: y,
            screenX: x + (window.screenX || 0), screenY: y + (window.screenY || 0), button: 0, buttons: buttons, detail: detail
        };
        var Kind = type.indexOf('pointer') === 0 && window.PointerEvent ? PointerEvent : MouseEvent;
        if (Kind === window.PointerEvent) { init.pointerId = 1; init.pointerType = 'mouse'; init.isPrimary = true; }
        return target.dispatchEvent(new Kind(type, init));
    }

    function focusable(el) {
        for (var node = el; node && node.nodeType === 1; node = node.parentElement) {
            if (node.tabIndex >= 0 || node.isContentEditable || /^(input|select|textarea|button|a)$/.test(node.localName)) return node;
        }
        return null;
    }

    // Where the element is, as a part of the page's width and height: for the pointer in a recording.
    function where(args) {
        var el = resolve(args, false);
        reveal(el);
        var box = el.getClientRects()[0];
        if (!box) return {};
        return { x: (box.left + box.width / 2) / innerWidth, y: (box.top + box.height / 2) / innerHeight };
    }

    function click(args) {
        var el = resolve(args, false);
        if (el.disabled) throw new Failure(short(el) + ' is disabled.');
        var before = mark();
        reveal(el);
        var rects = el.getClientRects();
        if (!rects.length) throw new Failure(short(el) + ' is not visible on the page.');
        var box = rects[0];
        var x = Math.min(Math.max(box.left + box.width / 2, 1), innerWidth - 1);
        var y = Math.min(Math.max(box.top + box.height / 2, 1), innerHeight - 1);
        var hit = document.elementFromPoint(x, y);
        var target = el;
        if (hit && (hit === el || el.contains(hit))) {
            target = hit;
        } else if (hit) {
            var ownLabel = el.labels && Array.prototype.some.call(el.labels, function (l) { return l.contains(hit); });
            if (!ownLabel && !args.force) throw new Failure(short(el) + ' is covered by ' + short(hit) + ' there. Close what covers it first, or set force to click it anyway.');
            if (ownLabel) target = hit;
        }
        var times = args.double ? 2 : 1;
        for (var n = 1; n <= times; n++) {
            mouse('pointerover', target, x, y, 0, 0);
            mouse('mouseover', target, x, y, 0, 0);
            mouse('pointermove', target, x, y, 0, 0);
            mouse('mousemove', target, x, y, 0, 0);
            mouse('pointerdown', target, x, y, n, 1);
            if (mouse('mousedown', target, x, y, n, 1)) {
                var focus = focusable(target);
                if (focus && focus !== document.activeElement) focus.focus({ preventScroll: true });
            }
            mouse('pointerup', target, x, y, n, 0);
            mouse('mouseup', target, x, y, n, 0);
            mouse('click', target, x, y, n, 0);
        }
        if (args.double) mouse('dblclick', target, x, y, 2, 0);
        return { did: (args.double ? 'Double-clicked ' : 'Clicked ') + short(el) + '.' + blocked(el), mark: before };
    }

    // A submit button of a form the browser will not send: which fields stop it.
    function blocked(el) {
        var button = el.closest && el.closest('button, input[type=submit], input[type=image]');
        var form = button && button.form;
        if (!form || (button.type !== 'submit' && button.type !== 'image') || form.noValidate || button.formNoValidate) return '';
        var bad = Array.prototype.filter.call(form.elements, function (field) { return field.willValidate && !field.validity.valid; });
        if (!bad.length) return '';
        return ' The form was not sent, its fields are not valid: ' + bad.slice(0, 8).map(function (field) {
            return short(field) + ': ' + field.validationMessage;
        }).join('; ') + '.';
    }

    function valueSetter(el) {
        var proto = el.localName === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        return Object.getOwnPropertyDescriptor(proto, 'value').set;
    }

    function typeText(args) {
        var el = resolve(args, true) || document.activeElement;
        if (!el || el === document.body || el === document.documentElement) throw new Failure('Say which field: no element has the keyboard focus.');
        if (el.localName === 'label' && el.control) el = el.control;
        if (!editable(el)) {
            var inside = el.querySelector && el.querySelector('input:not([type=hidden]), textarea, [contenteditable=""], [contenteditable=true]');
            if (inside && editable(inside)) el = inside;
            else throw new Failure(short(el) + ' does not take text.');
        }
        if (el.disabled) throw new Failure(short(el) + ' is disabled.');
        if (el.readOnly) throw new Failure(short(el) + ' is read-only.');
        var before = mark();
        var text = String(args.text == null ? '' : args.text);
        var replace = args.clear !== false;
        reveal(el);
        el.focus({ preventScroll: true });
        if (el.isContentEditable && el.localName !== 'input' && el.localName !== 'textarea') {
            var range = document.createRange();
            range.selectNodeContents(el);
            if (!replace) range.collapse(false);
            var selection = getSelection();
            selection.removeAllRanges();
            selection.addRange(range);
            if (text) document.execCommand('insertText', false, text);
            else if (replace) document.execCommand('delete');
        } else {
            var expected = (replace ? '' : el.value) + text;
            try {
                if (replace) el.select();
                else el.setSelectionRange(el.value.length, el.value.length);
            } catch (e) {}
            var done = false;
            try { done = text ? document.execCommand('insertText', false, text) : replace && document.execCommand('delete'); } catch (e) {}
            if (!done || el.value !== expected) {
                // fields WebKit types into differently (number, date), or a page that stops it
                valueSetter(el).call(el, expected);
                el.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'insertText', data: text }));
            }
            el.dispatchEvent(new Event('change', { bubbles: true }));
        }
        var did = 'Typed into ' + short(el) + '.';
        if (args.submit) did += ' ' + press({ key: 'Enter' }, el).did;
        return { did: did, mark: before };
    }

    function choose(args) {
        var el = resolve(args, false);
        if (el.localName === 'label' && el.control) el = el.control;
        if (el.localName !== 'select') throw new Failure(short(el) + ' is not a <select>: click it, then click the option.');
        if (el.disabled) throw new Failure(short(el) + ' is disabled.');
        var values = (args.values || []).map(String);
        if (!values.length) throw new Failure('Say which option (values).');
        if (values.length > 1 && !el.multiple) throw new Failure(short(el) + ' takes one option.');
        var before = mark();
        var picked = values.map(function (value) {
            var want = clean(value, 1000).toLowerCase();
            var option = Array.prototype.find.call(el.options, function (o) { return o.value === value; })
                || Array.prototype.find.call(el.options, function (o) { return clean(o.text, 1000).toLowerCase() === want; });
            if (!option) {
                var have = Array.prototype.map.call(el.options, function (o) { return quote(clean(o.text, 40)); }).join(', ');
                throw new Failure(short(el) + ' has no option ' + quote(value) + '. It has: ' + have + '.');
            }
            return option;
        });
        reveal(el);
        el.focus({ preventScroll: true });
        Array.prototype.forEach.call(el.options, function (o) { o.selected = picked.indexOf(o) >= 0; });
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
        return { did: 'Chose ' + picked.map(function (o) { return quote(clean(o.text, 60)); }).join(', ') + ' in ' + short(el) + '.', mark: before };
    }

    var KEY_NAMES = {
        enter: 'Enter', 'return': 'Enter', esc: 'Escape', escape: 'Escape', tab: 'Tab', space: ' ', backspace: 'Backspace',
        'delete': 'Delete', del: 'Delete', up: 'ArrowUp', down: 'ArrowDown', left: 'ArrowLeft', right: 'ArrowRight',
        arrowup: 'ArrowUp', arrowdown: 'ArrowDown', arrowleft: 'ArrowLeft', arrowright: 'ArrowRight', home: 'Home', end: 'End',
        pageup: 'PageUp', pagedown: 'PageDown'
    };
    var KEY_CODES = {
        Enter: 13, Tab: 9, Escape: 27, Backspace: 8, Delete: 46, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40,
        Home: 36, End: 35, PageUp: 33, PageDown: 34, ' ': 32
    };

    function tabbables() {
        var all = document.querySelectorAll('a[href], button, input:not([type=hidden]), select, textarea, summary, [tabindex], [contenteditable=""], [contenteditable=true]');
        return Array.prototype.filter.call(all, function (el) { return el.tabIndex >= 0 && !el.disabled && isVisible(el); });
    }

    function press(args, given) {
        var parts = String(args.key || '').split('+');
        var raw = parts.pop() || (parts.length ? '+' : '');
        var mods = parts.map(function (m) { return m.toLowerCase(); });
        var key = KEY_NAMES[raw.toLowerCase()] || (raw.length === 1 ? raw : raw.charAt(0).toUpperCase() + raw.slice(1));
        if (!key) throw new Failure('Say which key.');
        var shift = mods.indexOf('shift') >= 0, ctrl = mods.indexOf('control') >= 0 || mods.indexOf('ctrl') >= 0;
        var alt = mods.indexOf('alt') >= 0 || mods.indexOf('option') >= 0, meta = mods.indexOf('meta') >= 0 || mods.indexOf('cmd') >= 0 || mods.indexOf('command') >= 0;
        var el = given || resolve(args, true);
        if (el && el !== document.activeElement) el.focus({ preventScroll: true });
        el = el || document.activeElement || document.body;
        var before = mark();
        var printable = key.length === 1 && !ctrl && !meta;
        var note = '';
        var code = key.length === 1 ? (/[a-z]/i.test(key) ? 'Key' + key.toUpperCase() : /\d/.test(key) ? 'Digit' + key : key === ' ' ? 'Space' : '') : key;
        var keyCode = KEY_CODES[key] || (key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0);
        function fire(type) {
            var event = new KeyboardEvent(type, {
                key: key, code: code, bubbles: true, cancelable: true, composed: true, view: window,
                shiftKey: shift, ctrlKey: ctrl, altKey: alt, metaKey: meta
            });
            var legacy = type === 'keypress' ? key.charCodeAt(0) : keyCode;
            Object.defineProperty(event, 'keyCode', { get: function () { return legacy; } });
            Object.defineProperty(event, 'which', { get: function () { return legacy; } });
            return el.dispatchEvent(event);
        }
        if (fire('keydown')) {
            var tag = el.localName;
            if (printable) {
                if (fire('keypress') && editable(el)) document.execCommand('insertText', false, key);
            } else if (key === 'Enter') {
                if (fire('keypress')) {
                    if (tag === 'textarea') document.execCommand('insertLineBreak') || document.execCommand('insertText', false, '\n');
                    else if (el.isContentEditable) document.execCommand('insertParagraph');
                    else if (tag === 'input' && el.form) {
                        var submitter = el.form.querySelector('button:not([type]), button[type=submit], input[type=submit]');
                        note = submitter ? blocked(submitter) : '';
                        if (el.form.requestSubmit) el.form.requestSubmit();
                        else el.form.submit();
                    } else if (/^(a|button|summary)$/.test(tag) || /^(button|link|menuitem|tab|option)$/.test(el.getAttribute('role') || '')) el.click();
                }
            } else if (key === 'Tab') {
                var list = tabbables();
                if (list.length) {
                    var at = list.indexOf(el);
                    var next = shift ? list[at <= 0 ? list.length - 1 : at - 1] : list[at < 0 || at === list.length - 1 ? 0 : at + 1];
                    next.focus();
                }
            } else if (key === 'Backspace' && editable(el)) {
                document.execCommand('delete');
            } else if (key === 'Delete' && editable(el)) {
                document.execCommand('forwardDelete');
            }
        }
        var target = el;
        fire('keyup');
        if (key === ' ' && !editable(target) && (/^(button|summary)$/.test(target.localName) || (target.localName === 'input' && /^(checkbox|radio|button|submit)$/.test(target.type)) || /^(button|checkbox|switch|tab|menuitem)$/.test(target.getAttribute('role') || ''))) {
            target.click();
        }
        var now = document.activeElement;
        var did = 'Pressed ' + args.key + ' on ' + short(target) + '.' + note;
        if (key === 'Tab') did += ' The focus is on ' + short(now) + ' now.';
        return { did: did, mark: before };
    }

    function scroller() {
        var page = document.scrollingElement || document.documentElement;
        if (page.scrollHeight > innerHeight + 1) return null;
        // an app that scrolls a panel of its own: the largest one in view
        var best = null, bestArea = 0;
        var all = document.body ? document.body.getElementsByTagName('*') : [];
        for (var i = 0; i < all.length && i < 5000; i++) {
            var el = all[i];
            if (el.scrollHeight <= el.clientHeight + 1) continue;
            var overflow = getComputedStyle(el).overflowY;
            if (overflow !== 'auto' && overflow !== 'scroll' && overflow !== 'overlay') continue;
            var area = el.clientWidth * el.clientHeight;
            if (area > bestArea) { best = el; bestArea = area; }
        }
        return best || page;
    }

    function scroll(args) {
        var el = resolve(args, true);
        if (el) {
            reveal(el);
            return { did: 'Scrolled ' + short(el) + ' into view.', mark: mark() };
        }
        var box = scroller();
        var height = box ? box.clientHeight : innerHeight;
        var page = box || document.scrollingElement || document.documentElement;
        var target = box || window;
        var step = args.pixels ? Math.abs(args.pixels) : Math.round(height * 0.8);
        switch (args.direction || 'down') {
            case 'up': target.scrollBy({ top: -step, behavior: 'instant' }); break;
            case 'top': target.scrollTo({ top: 0, behavior: 'instant' }); break;
            case 'bottom': target.scrollTo({ top: page.scrollHeight, behavior: 'instant' }); break;
            default: target.scrollBy({ top: step, behavior: 'instant' });
        }
        if (page.scrollHeight <= height + 1) return { did: 'Nothing to scroll: all of it is in view.', mark: mark() };
        var top = box ? box.scrollTop : scrollY;
        return { did: 'Scrolled ' + (box ? short(box) : 'the page') + ' to ' + Math.round(top) + ' of ' + page.scrollHeight + ' px.', mark: mark() };
    }

    function check(args) {
        var found = false;
        if (args.selector) {
            var el;
            try { el = document.querySelector(args.selector); } catch (e) { throw new Failure('Not a valid CSS selector: ' + args.selector); }
            found = !!el && isVisible(el);
        }
        if (args.text != null && (found || !args.selector)) {
            var text = document.body ? textOf(document.body) : '';
            found = text.toLowerCase().indexOf(String(args.text).toLowerCase()) >= 0;
        }
        return { found: found };
    }

    function serialize(value) {
        if (value === undefined) return 'undefined';
        var seen = [];
        var text;
        try {
            text = JSON.stringify(value, function (key, v) {
                if (v instanceof Element) return '<' + short(v) + '>';
                if (v instanceof Node) return '#' + v.nodeName;
                if (typeof v === 'function') return 'function ' + (v.name || '') + '()';
                if (typeof v === 'bigint') return v.toString();
                if (v === window) return '[window]';
                if (v && typeof v === 'object') {
                    if (seen.indexOf(v) >= 0) return '[circular]';
                    seen.push(v);
                    if (v instanceof Map) return Array.from(v.entries());
                    if (v instanceof Set) return Array.from(v);
                }
                return v;
            }, 2);
        } catch (e) {
            text = String(value);
        }
        if (text === undefined) text = String(value);
        return text.length > 30000 ? text.slice(0, 30000) + '\n… (cut at 30000 characters)' : text;
    }

    // browser_evaluate: `src` as an expression, else as a function body. A syntax error is
    // caught here instead of reaching the page's error handler; `blocked` when the page's
    // Content-Security-Policy allows no eval (the app then runs it directly).
    function evaluate(src) {
        var AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
        var fn = null;
        try {
            fn = new AsyncFunction('return (' + src + '\n)');
        } catch (e) {
            if (!(e instanceof SyntaxError)) return Promise.resolve({ blocked: true });
            try {
                fn = new AsyncFunction(src);
            } catch (e2) {
                if (!(e2 instanceof SyntaxError)) return Promise.resolve({ blocked: true });
                return Promise.resolve({ error: 'The script does not parse: ' + e2.message });
            }
        }
        return fn().then(function (value) {
            return { text: serialize(value) };
        }, function (e) {
            return { error: 'The script threw ' + show(e) };
        });
    }

    var TOOLS = {
        snapshot: snapshot,
        status: function () { return { text: status() }; },
        console: consoleText,
        network: network,
        mark: mark,
        after: after,
        where: where,
        click: click,
        type: typeText,
        select: choose,
        press: function (args) { return press(args); },
        scroll: scroll,
        reveal: function (args) {
            var el = resolve(args, true);
            if (el) reveal(el);
            return { done: true };
        },
        check: check
    };

    window.__tandomAgent = {
        version: VERSION,
        serialize: serialize,
        show: show,
        evaluate: evaluate,
        run: function (name, args) {
            try {
                return TOOLS[name](args || {});
            } catch (e) {
                if (e instanceof Failure) return { error: e.message };
                return { error: 'The page script failed: ' + show(e) };
            }
        }
    };
})();
