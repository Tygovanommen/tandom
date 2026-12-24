// "Point at an element": the body of an async function that BrowserPanel::call_js runs in the page.
// It outlines what is under the mouse and gives the element that is clicked as JSON, or '' when the
// user pressed Escape or the panel called it off. The outline stays, for the screenshot, until
// `__tandomPick.end()`. The page itself gets none of the mouse and key events meanwhile.
if (window.__tandomPick) window.__tandomPick.end();

var MAX_HTML = 2000, MAX_TEXT = 300;
var host = document.createElement('div');
host.style.cssText = 'all:initial;position:fixed;inset:0;z-index:2147483647;pointer-events:none';
var root = host.attachShadow({ mode: 'closed' });
// styles from script only: a page's Content-Security-Policy may forbid a <style>
function part(css) {
    var el = document.createElement('div');
    el.style.cssText = css;
    root.appendChild(el);
    return el;
}
var box = part('position:fixed;box-sizing:border-box;border:2px solid #d97757;background:rgba(217,119,87,.14);border-radius:3px;display:none');
var tag = part('position:fixed;font:12px/18px ui-monospace,Menlo,monospace;background:#d97757;color:#fff;padding:0 6px;border-radius:3px;white-space:nowrap;display:none');
document.documentElement.appendChild(host);

var current = null;

function short(el) {
    var name = el.localName;
    if (el.id) return name + '#' + el.id;
    var classes = Array.prototype.slice.call(el.classList, 0, 2);
    return name + classes.map(function (c) { return '.' + c; }).join('');
}

function draw() {
    if (!current || !current.isConnected) {
        box.style.display = tag.style.display = 'none';
        return;
    }
    var r = current.getBoundingClientRect();
    box.style.display = 'block';
    box.style.left = r.left + 'px';
    box.style.top = r.top + 'px';
    box.style.width = r.width + 'px';
    box.style.height = r.height + 'px';
    tag.textContent = short(current) + '  ' + Math.round(r.width) + ' × ' + Math.round(r.height);
    tag.style.display = 'block';
    var above = r.top - 22 >= 0;
    tag.style.top = (above ? r.top - 22 : Math.min(r.bottom + 4, innerHeight - 22)) + 'px';
    tag.style.left = Math.max(2, Math.min(r.left, innerWidth - tag.offsetWidth - 2)) + 'px';
}

// also inside the open shadow roots of web components
function at(x, y) {
    var el = document.elementFromPoint(x, y);
    while (el && el.shadowRoot) {
        var inner = el.shadowRoot.elementFromPoint(x, y);
        if (!inner || inner === el) break;
        el = inner;
    }
    return el;
}

// a selector that finds only this element, as short as a parent with an id allows
function selector(el) {
    var parts = [], scope = el.getRootNode();
    var one = function (s) { try { return scope.querySelectorAll(s).length === 1; } catch (e) { return false; } };
    for (var node = el; node && node.nodeType === 1; node = node.parentElement) {
        if (node.id && one('#' + CSS.escape(node.id))) {
            parts.unshift('#' + CSS.escape(node.id));
            break;
        }
        var part = node.localName, parent = node.parentElement;
        if (parent) {
            var same = Array.prototype.filter.call(parent.children, function (c) { return c.localName === node.localName; });
            if (same.length > 1) part += ':nth-of-type(' + (same.indexOf(node) + 1) + ')';
        }
        parts.unshift(part);
    }
    return parts.join(' > ');
}

// the component the element comes from, when a development build of the framework tells
function component(el) {
    for (var node = el; node; node = node.parentElement) {
        var inspector = node.getAttribute && (node.getAttribute('data-v-inspector') || node.getAttribute('data-astro-source-file') || node.getAttribute('data-source'));
        if (inspector) return inspector;
        var vue = node.__vueParentComponent;
        while (vue) {
            if (vue.type && vue.type.__file) return vue.type.__file;
            vue = vue.parent;
        }
        if (node.__svelte_meta && node.__svelte_meta.loc) return node.__svelte_meta.loc.file + ':' + node.__svelte_meta.loc.line;
        var key = Object.keys(node).find(function (k) { return k.indexOf('__reactFiber$') === 0; });
        for (var fiber = key && node[key]; fiber; fiber = fiber.return) {
            if (fiber._debugSource) return fiber._debugSource.fileName + ':' + fiber._debugSource.lineNumber;
            var type = fiber.type && (fiber.type.displayName || fiber.type.name);
            if (typeof fiber.type === 'function' && type) return '<' + type + '>';
        }
    }
    return '';
}

// what was typed into the page is nobody's business: only what the HTML says, and no hidden tokens
function html(el) {
    var copy = el.cloneNode(true);
    [copy].concat(Array.prototype.slice.call(copy.querySelectorAll('input'))).forEach(function (input) {
        if (input.localName === 'input' && /^(password|hidden)$/i.test(input.type)) input.removeAttribute('value');
    });
    copy.querySelectorAll('script,style').forEach(function (s) { s.textContent = ''; });
    var text = copy.outerHTML;
    return text.length > MAX_HTML ? text.slice(0, MAX_HTML) + '…' : text;
}

function describe(el) {
    var r = el.getBoundingClientRect(), style = getComputedStyle(el), styles = {};
    ['display', 'position', 'color', 'background-color', 'font-family', 'font-size', 'font-weight', 'line-height', 'margin', 'padding', 'border', 'border-radius', 'gap', 'flex-direction', 'align-items', 'justify-content', 'grid-template-columns', 'box-shadow', 'opacity', 'z-index', 'overflow'].forEach(function (name) {
        var value = style.getPropertyValue(name);
        // what every element has says nothing
        if (name === 'opacity' && value === '1' || name === 'flex-direction' && !/flex/.test(style.display)) return;
        if (value && !/^(normal|none|auto|static|visible|0px|0|rgba\(0, 0, 0, 0\))$/.test(value) && !/^0px none/.test(value)) styles[name] = value;
    });
    var text = (el.innerText || '').replace(/\s+/g, ' ').trim();
    return JSON.stringify({
        url: location.href,
        name: short(el),
        selector: selector(el),
        inside: el.getRootNode() !== document ? short(el.getRootNode().host) : '',
        component: component(el),
        text: text.length > MAX_TEXT ? text.slice(0, MAX_TEXT) + '…' : text,
        x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height),
        viewWidth: innerWidth, viewHeight: innerHeight,
        styles: styles,
        html: html(el)
    });
}

return await new Promise(function (resolve) {
    var MOUSE = ['pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click', 'dblclick', 'auxclick', 'contextmenu', 'touchstart', 'touchend'];
    function stop(e) {
        e.preventDefault();
        e.stopImmediatePropagation();
    }
    function move(e) {
        current = at(e.clientX, e.clientY);
        draw();
    }
    function mouse(e) {
        stop(e);
        if (e.type !== 'click') return;
        current = at(e.clientX, e.clientY);
        draw();
        if (!current) return;
        off();
        var said = describe(current);
        // drawn once more before the screenshot
        requestAnimationFrame(function () { requestAnimationFrame(function () { resolve(said); }); });
        setTimeout(function () { resolve(said); }, 300);
    }
    function key(e) {
        stop(e);
        if (e.key === 'Escape' && e.type === 'keydown') end();
    }
    function off() {
        removeEventListener('mousemove', move, true);
        removeEventListener('scroll', draw, true);
        MOUSE.forEach(function (name) { removeEventListener(name, mouse, true); });
        ['keydown', 'keyup', 'keypress'].forEach(function (name) { removeEventListener(name, key, true); });
        document.documentElement.style.cursor = cursor;
    }
    function end() {
        off();
        host.remove();
        delete window.__tandomPick;
        resolve('');
    }
    var cursor = document.documentElement.style.cursor;
    document.documentElement.style.cursor = 'crosshair';
    addEventListener('mousemove', move, true);
    addEventListener('scroll', draw, true);
    MOUSE.forEach(function (name) { addEventListener(name, mouse, { capture: true, passive: false }); });
    ['keydown', 'keyup', 'keypress'].forEach(function (name) { addEventListener(name, key, true); });
    window.__tandomPick = { end: end };
});
