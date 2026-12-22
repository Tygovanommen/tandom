// Only in a trial of an extension's update (`extensions::trial`): checks that a message from one
// of its pages still reaches its background. The page asks until it hears back, as the
// background needs a moment to start.
{
    const runtime = globalThis.browser?.runtime;
    if (runtime && location.pathname === '/manifest.json') {
        setInterval(() => runtime.sendMessage({ tandomTrial: true }).then(answer => { globalThis.tandomTrial ||= answer === 'works'; }, () => {}), 1000);
    } else if (runtime) {
        runtime.onMessage.addListener(message => (message?.tandomTrial ? Promise.resolve('works') : undefined));
    }
}
