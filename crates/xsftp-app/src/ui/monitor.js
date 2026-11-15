// Only the widget rectangles receive pointer events. Dragging uses pointer
// capture, never a page-sized overlay that would block file/terminal controls.
if (!window.__xsftpMonitorFront) {
    const observed = new Set();
    const limit = (value, min, max) => Math.max(min, Math.min(value, max));
    const bounds = () => ({left: 4, top: 44, right: innerWidth - 4, bottom: innerHeight - 8});
    const clamp = (el, x, y) => {
        const r = el.getBoundingClientRect();
        const b = bounds();
        el.style.left = `${limit(x, b.left, b.right - r.width)}px`;
        el.style.top = `${limit(y, b.top, b.bottom - r.height)}px`;
    };
    const fit = el => {
        const r = el.getBoundingClientRect();
        clamp(el, r.left, r.top);
    };
    window.__xsftpMonitorFront = el => {
        document.querySelectorAll('.monitor-window').forEach(other => {
            other.dataset.monitorFront = other === el ? '1' : '0';
        });
    };
    const setSize = (el, left, top, width, height) => {
        el.dataset.monitorSized = '1';
        el.style.width = `${width}px`;
        el.style.setProperty('--monitor-height', `${height}px`);
        clamp(el, left, top);
    };
    let drag = null;
    const stop = event => {
        if (!drag || (event && event.pointerId !== drag.id)) return;
        const current = drag;
        drag = null;
        delete current.el.dataset.monitorResizing;
        if (current.target.hasPointerCapture(current.id)) current.target.releasePointerCapture(current.id);
    };
    const resize = new ResizeObserver(entries => entries.forEach(({target}) => fit(target)));
    const place = () => {
        document.querySelectorAll('.monitor-window').forEach((el, index) => {
            if (observed.has(el)) return;
            observed.add(el);
            clamp(el, innerWidth - el.offsetWidth - 20 - index * 24, 76 + index * 24);
            resize.observe(el);
            window.__xsftpMonitorFront(el);
        });
        for (const el of observed) {
            if (!el.isConnected) {
                if (drag?.el === el) stop();
                resize.unobserve(el);
                observed.delete(el);
            }
        }
    };
    window.__xsftpPlaceMonitors = place;
    let scheduled = false;
    new MutationObserver(() => {
        if (!scheduled) {
            scheduled = true;
            requestAnimationFrame(() => { scheduled = false; place(); });
        }
    }).observe(document.body, {childList: true, subtree: true});
    addEventListener('resize', () => observed.forEach(fit));
    document.addEventListener('pointerdown', event => {
        const el = event.target.closest?.('.monitor-window');
        if (!el) return;
        window.__xsftpMonitorFront(el);
        if (event.button !== 0 || drag) return;
        const handle = event.target.closest('[data-monitor-resize]');
        const head = event.target.closest('.monitor-head');
        if (handle && el.dataset.monitorCollapsed === 'true') return;
        if (!handle && (!head || event.target.closest('button, input, select'))) return;
        event.preventDefault();
        const r = el.getBoundingClientRect();
        const target = handle || head;
        drag = {el, target, edge: handle?.dataset.monitorResize, id: event.pointerId, x: event.clientX, y: event.clientY,
            left: r.left, top: r.top, width: r.width, height: r.height, right: r.right, bottom: r.bottom};
        if (handle) el.dataset.monitorResizing = '1';
        target.setPointerCapture(event.pointerId);
    });
    document.addEventListener('pointermove', event => {
        if (!drag || event.pointerId !== drag.id) return;
        if (!drag.el.isConnected) { stop(); return; }
        const dx = event.clientX - drag.x, dy = event.clientY - drag.y;
        if (!drag.edge) { clamp(drag.el, drag.left + dx, drag.top + dy); return; }
        const b = bounds();
        const minWidth = Math.min(280, b.right - b.left), minHeight = Math.min(260, b.bottom - b.top);
        let {left, top, width, height} = drag;
        if (drag.edge.includes('e')) width = limit(drag.width + dx, minWidth, b.right - left);
        if (drag.edge.includes('s')) height = limit(drag.height + dy, minHeight, b.bottom - top);
        if (drag.edge.includes('w')) { left = limit(drag.left + dx, b.left, drag.right - minWidth); width = drag.right - left; }
        if (drag.edge.includes('n')) { top = limit(drag.top + dy, b.top, drag.bottom - minHeight); height = drag.bottom - top; }
        setSize(drag.el, left, top, width, height);
    });
    document.addEventListener('pointerup', stop);
    document.addEventListener('pointercancel', stop);
    document.addEventListener('lostpointercapture', stop);
    document.addEventListener('keydown', event => {
        const handle = event.target.closest?.('.monitor-resize-corner');
        if (!handle && !event.target.matches?.('.monitor-head')) return;
        const offsets = {ArrowLeft: [-10, 0], ArrowRight: [10, 0], ArrowUp: [0, -10], ArrowDown: [0, 10]};
        const delta = offsets[event.key];
        if (!delta) return;
        event.preventDefault();
        const el = event.target.closest('.monitor-window');
        const r = el.getBoundingClientRect();
        if (handle) {
            const b = bounds();
            setSize(el, r.left, r.top,
                limit(r.width + delta[0], Math.min(280, b.right - b.left), b.right - r.left),
                limit(r.height + delta[1], Math.min(260, b.bottom - b.top), b.bottom - r.top));
        } else {
            clamp(el, r.left + delta[0], r.top + delta[1]);
        }
    });
}
window.__xsftpPlaceMonitors();
