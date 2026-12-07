function remudaImagePan(image, viewport, fitHeight) {
    let zoom = 1;
    let pan;
    function fit() {
        if (!image.naturalWidth) return;
        let scale = Math.min(1, viewport.clientWidth / image.naturalWidth);
        if (fitHeight) scale = Math.min(scale, viewport.clientHeight / image.naturalHeight);
        image.style.width = (image.naturalWidth * scale * zoom) + 'px';
        image.style.cursor = zoom > 1 ? 'grab' : 'auto';
    }
    function setZoom(value) {
        zoom = Math.max(0.25, Math.min(8, value));
        fit();
        if (zoom === 1) viewport.scrollTo(0, 0);
    }
    image.addEventListener('load', fit);
    const resize = new ResizeObserver(fit);
    resize.observe(viewport);
    image.addEventListener('pointerdown', event => {
        if (event.button !== 0 || event.pointerType !== 'mouse' || zoom <= 1) return;
        image.setPointerCapture(event.pointerId);
        pan = {x: event.clientX, y: event.clientY, left: viewport.scrollLeft, top: viewport.scrollTop};
        image.style.cursor = 'grabbing';
        event.preventDefault();
    });
    image.addEventListener('pointermove', event => {
        if (pan) viewport.scrollTo(pan.left + pan.x - event.clientX, pan.top + pan.y - event.clientY);
    });
    image.addEventListener('lostpointercapture', () => {
        pan = undefined;
        image.style.cursor = zoom > 1 ? 'grab' : 'auto';
    });
    fit();
    return {setZoom, scaleBy: factor => setZoom(zoom * factor), close: () => resize.disconnect()};
}
