(() => {
    const renderer = globalThis.mermaid;
    if (!renderer) return;

    const nonce = document.currentScript.nonce;
    const limits = { maxTextSize: 32768, maxEdges: 400 };
    renderer.initialize({
        ...limits,
        securityLevel: 'strict',
        startOnLoad: false,
        suppressErrorRendering: true,
        htmlLabels: false,
        theme: matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'default',
        secure: [
            'secure', 'securityLevel', 'startOnLoad', 'maxTextSize', 'maxEdges',
            'suppressErrorRendering', 'htmlLabels',
        ],
    });

    async function render() {
        const blocks = [...document.querySelectorAll('pre > code.language-mermaid')];
        for (const [index, block] of blocks.slice(0, 12).entries()) {
            const source = block.textContent;
            const code = block.parentElement;
            try {
                if (source.length > limits.maxTextSize) throw new Error('Diagram too large');
                const { svg } = await renderer.render(`diagram-${nonce}-${index}`, source);
                const figure = document.createElement('figure');
                figure.className = 'remuda-diagram';
                figure.style.cssText = 'margin: 1em 0; overflow: auto';
                figure.innerHTML = svg;
                code.replaceWith(figure);
            } catch {
                code.dataset.diagramError = '';
                const note = document.createElement('small');
                note.textContent = 'Diagram could not be rendered.';
                code.before(note);
            }
        }
    }

    void render();
})();
