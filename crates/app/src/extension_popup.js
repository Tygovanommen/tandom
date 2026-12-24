// Asked every second of a popup that was just opened (`extensions::watch`), with the extension's
// name. Gives '' once the popup shows something. When it still shows nothing after a while, that
// is said over it, and the errors of its code (kept by `extension_polyfill.js`) are given, once.
name => {
    const PATIENCE = 5000;
    const ID = 'tandom-popup-failed';
    const root = document.documentElement;
    const said = document.getElementById(ID);
    const visible = element => {
        const { width, height } = element.getBoundingClientRect();
        return width > 1 && height > 1 && getComputedStyle(element).visibility === 'visible';
    };
    // The message is outside the body. What is in a shadow root can not be judged from here.
    const filled = () =>
        !!document.body?.innerText.trim() ||
        [...(document.body?.querySelectorAll('*') ?? [])].some(element => (element.shadowRoot || element.matches('img, svg, canvas, video, iframe, input, button')) && visible(element));

    if (filled()) {
        // it was only slow
        if (said) {
            said.remove();
            root.style.minWidth = root.style.minHeight = '';
        }
        return '';
    }
    if (said || performance.now() < PATIENCE) return undefined;

    const errors = globalThis.tandomErrors ?? [];
    const add = (parent, tag, text, style) => {
        const element = parent.appendChild(document.createElement(tag));
        element.textContent = text;
        Object.assign(element.style, style);
        return element;
    };
    const font = '13px/1.5 -apple-system, sans-serif';
    // an empty popup may have no size
    root.style.minWidth = '320px';
    root.style.minHeight = '220px';
    const box = add(root, 'div', '', {
        position: 'fixed', inset: '0', zIndex: '2147483647', boxSizing: 'border-box', padding: '24px', overflow: 'auto', colorScheme: 'light dark',
        background: 'Canvas', color: 'CanvasText', font, display: 'flex', flexDirection: 'column', alignItems: 'center', gap: '12px', textAlign: 'center',
    });
    box.id = ID;
    box.setAttribute('role', 'alert');
    add(box, 'div', `${name} didn't start`, { fontSize: '15px', fontWeight: '600', marginTop: 'auto' });
    add(box, 'div', 'Its window stayed empty. If trying again does not help, turn it off and on in Settings → Extensions.', {});
    // the extension's own styles may have made a button plain text
    const button = { font, padding: '4px 14px', border: '1px solid GrayText', borderRadius: '6px', background: 'ButtonFace', color: 'ButtonText', cursor: 'pointer' };
    add(box, 'button', 'Try again', button).onclick = () => location.reload();
    add(box, 'div', errors.at(-1) ?? '', { marginBottom: 'auto', font: '11px/1.4 ui-monospace, monospace', opacity: '0.7', overflowWrap: 'anywhere', userSelect: 'text' });
    return errors.join(' | ') || 'no error in its code';
}
