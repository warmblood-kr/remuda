function installPreviewInteractions(openLink, showImages) {
    if (window !== window.top) return;
    const closest = Function.call.bind(Element.prototype.closest);
    const anchorHref = Function.call.bind(Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, 'href').get);

    if (showImages) {
        const addStyles = () => {
            const style = document.createElement('style');
            style.textContent = `
                a[href] { cursor: pointer }
                img { cursor: zoom-in }
                dialog[data-remuda-image] { box-sizing: border-box; inset: 0; width: 100%; height: 100%;
                    max-width: none; max-height: none; margin: 0; padding: 0; border: 0;
                    color: CanvasText; background: Canvas; overflow: hidden; }
                dialog[data-remuda-image] > header { display: flex; padding: 6px; gap: 6px;
                    justify-content: end; flex: none; }
                dialog[data-remuda-image] button { cursor: pointer; padding: 6px 10px; font: inherit; }
                dialog[data-remuda-image] > section { flex: 1; min-height: 0; overflow: auto; }
                dialog[data-remuda-image] img { display: block; max-width: none; height: auto;
                    margin: 0 auto; user-select: none; }
            `;
            document.head.append(style);
        };
        if (document.head) addStyles();
        else document.addEventListener('DOMContentLoaded', addStyles, {once: true});

        // Handle an image before an enclosing link or the document's own click handler.
        document.addEventListener('click', event => {
            if (!event.isTrusted || !(event.target instanceof HTMLImageElement)) return;
            const image = event.target;
            if (!image.naturalWidth || closest(image, 'dialog[data-remuda-image]')) return;
            event.preventDefault();
            event.stopImmediatePropagation();
            expandImage(image);
        }, true);
    }

    if (openLink) {
        window.addEventListener('click', event => {
            if (!event.isTrusted || event.defaultPrevented || !(event.target instanceof Element)) return;
            const anchor = closest(event.target, 'a[href]');
            if (!(anchor instanceof HTMLAnchorElement)) return;
            const href = anchorHref(anchor);
            const next = new URL(href);
            if (next.protocol === location.protocol && next.host === location.host
                && next.pathname === location.pathname && next.search === location.search) return;
            event.preventDefault();
            openLink(href);
        });
    }
}

function expandImage(original) {
    const dialog = document.createElement('dialog');
    dialog.dataset.remudaImage = '';
    dialog.setAttribute('aria-label', original.alt || 'Image preview');
    dialog.style.flexDirection = 'column';
    const toolbar = document.createElement('header');
    const viewport = document.createElement('section');
    const image = document.createElement('img');
    image.src = original.currentSrc || original.src;
    image.alt = original.alt;
    image.draggable = false;
    viewport.append(image);
    dialog.append(toolbar, viewport);
    document.body.append(dialog);
    dialog.showModal();
    dialog.style.display = 'flex';
    const pan = remudaImagePan(image, viewport, true);
    for (const [icon, label, action] of [
        ['−', 'Zoom out', () => pan.scaleBy(0.8)],
        ['+', 'Zoom in', () => pan.scaleBy(1.25)],
        ['Fit', 'Fit image', () => pan.setZoom(1)],
        ['×', 'Close image', () => dialog.close()],
    ]) {
        const button = document.createElement('button');
        button.type = 'button';
        button.textContent = icon;
        button.setAttribute('aria-label', label);
        button.title = label;
        button.addEventListener('click', action);
        toolbar.append(button);
    }
    toolbar.lastElementChild.focus();
    dialog.addEventListener('close', () => {
        pan.close();
        dialog.remove();
        original.closest('a[href], button, [tabindex]')?.focus();
    }, {once: true});
}
