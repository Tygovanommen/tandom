// "Point at an element": the body of an async function that BrowserPanel::call_js runs in the page.
// It outlines what is under the mouse and gives the element that is clicked as JSON, or '' when the
// user pressed Escape or the panel called it off. The arrow keys go to the element around it and
// back, Return takes it. The outline stays, for the screenshot, until `__tandomPick.end()`. The page
// itself gets none of the mouse and key events meanwhile.
if (window.__tandomPick) window.__tandomPick.end();

var MAX_HTML = 2000, MAX_TEXT = 300;
var host = document.createElement('div');
// It lies over the page and takes the mouse: a disabled button and a frame would keep the events.
host.style.cssText = 'all:initial;position:fixed;inset:0;z-index:2147483647;cursor:crosshair';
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
var hint = part('position:fixed;left:50%;transform:translateX(-50%);bottom:16px;font:12px/18px -apple-system,sans-serif;background:rgba(30,30,30,.92);color:#fff;padding:5px 12px;border-radius:8px;white-space:nowrap;box-shadow:0 2px 10px rgba(0,0,0,.3)');
hint.textContent = 'Click an element  ·  ↑ ↓ to go out or in  ·  Esc to stop';
document.documentElement.appendChild(host);
// above a dialog of the page too, which is in the top layer
try { host.popover = 'manual'; host.showPopover(); } catch (e) {}

// `under` is the element under the mouse, `current` the outlined one: that one, or one around it.
// `inner` are the elements the arrow keys came out of, to go back into.
var current = null, under = null, inner = [], mouseX = -1, mouseY = -1;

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
    host.style.pointerEvents = 'none';
    var el = document.elementFromPoint(x, y);
    while (el && el.shadowRoot) {
        var inner = el.shadowRoot.elementFromPoint(x, y);
        if (!inner || inner === el) break;
        el = inner;
    }
    host.style.pointerEvents = 'auto';
    return el;
}

// The mouse is on another element, or the page moved under it. What the arrow keys chose stays while
// it is on the same one.
function look() {
    var el = mouseX < 0 ? null : at(mouseX, mouseY);
    if (el && el !== under) {
        under = current = el;
        inner = [];
    }
    draw();
}

function around(el) {
    return el.parentElement || (el.getRootNode().host || null);
}

function step(out) {
    if (!current || !current.isConnected) {
        current = at(innerWidth / 2, innerHeight / 2);
        inner = [];
    } else if (out) {
        var outer = around(current);
        if (outer) {
            inner.push(current);
            current = outer;
        }
    } else {
        current = inner.pop() || (current.shadowRoot || current).firstElementChild || current;
    }
    draw();
}

// the part of the page a wheel over `el` scrolls; null for the page itself
function scroller(el, dx, dy) {
    for (; el && el !== document.body && el !== document.documentElement; el = around(el)) {
        var style = getComputedStyle(el);
        var can = function (overflow, by, pos, size, all) {
            return by && /auto|scroll/.test(overflow) && (by < 0 ? pos > 0 : pos + size < all - 1);
        };
        if (can(style.overflowY, dy, el.scrollTop, el.clientHeight, el.scrollHeight) || can(style.overflowX, dx, el.scrollLeft, el.clientWidth, el.scrollWidth)) return el;
    }
    return null;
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
    var MOVES = ['mousemove', 'pointermove', 'mouseover', 'mouseout', 'pointerover', 'pointerout'];
    var KEYS = ['keydown', 'keyup', 'keypress'];
    var picked = false;
    function stop(e) {
        e.preventDefault();
        e.stopImmediatePropagation();
    }
    function move(e) {
        e.stopImmediatePropagation();
        if (picked || e.type !== 'mousemove') return;
        mouseX = e.clientX;
        mouseY = e.clientY;
        // out of the way of what is under it
        var low = mouseY > innerHeight - 80;
        hint.style.top = low ? '16px' : 'auto';
        hint.style.bottom = low ? 'auto' : '16px';
        look();
    }
    function mouse(e) {
        stop(e);
        if (e.type !== 'click' || picked) return;
        mouseX = e.clientX;
        mouseY = e.clientY;
        look();
        pick();
    }
    function wheel(e) {
        e.stopImmediatePropagation();
        var el = scroller(at(e.clientX, e.clientY), e.deltaX, e.deltaY);
        if (!el || e.ctrlKey) return;
        e.preventDefault();
        var unit = e.deltaMode === 1 ? 16 : 1;
        el.scrollBy({ left: e.deltaX * unit, top: e.deltaY * unit, behavior: 'instant' });
    }
    function pick() {
        if (!current || !current.isConnected) return;
        picked = true;
        hint.style.display = 'none';
        var said = describe(current);
        // drawn once more before the screenshot
        requestAnimationFrame(function () { requestAnimationFrame(function () { resolve(said); }); });
        setTimeout(function () { resolve(said); }, 300);
    }
    function key(e) {
        // the app's own shortcuts keep working: a key the page leaves goes to the app
        if (e.metaKey || e.ctrlKey) return e.stopImmediatePropagation();
        stop(e);
        if (e.type !== 'keydown') return;
        if (e.key === 'Escape') end();
        else if (picked) return;
        else if (e.key === 'ArrowUp' || e.key === 'ArrowDown') step(e.key === 'ArrowUp');
        else if (e.key === 'Enter' && !e.repeat) pick();
    }
    function listen(on) {
        var set = on ? addEventListener : removeEventListener;
        MOVES.forEach(function (name) { set(name, move, true); });
        MOUSE.forEach(function (name) { set(name, mouse, { capture: true, passive: false }); });
        KEYS.forEach(function (name) { set(name, key, true); });
        set('wheel', wheel, { capture: true, passive: false });
        set('scroll', look, true);
        set('resize', draw, true);
    }
    function end() {
        listen(false);
        host.remove();
        delete window.__tandomPick;
        resolve('');
    }
    // the keys would go to a frame that has the focus
    var focused = document.activeElement;
    if (focused && /^i?frame$/.test(focused.localName)) focused.blur();
    listen(true);
    window.__tandomPick = { end: end };
});
