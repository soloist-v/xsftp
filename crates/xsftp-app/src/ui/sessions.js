// Keep keyboard navigation in the session dialog, including its custom selects.
requestAnimationFrame(() => {
    const dialog = document.getElementById('session-manager');
    if (!dialog) return;
    dialog.addEventListener('keydown', event => {
        if (event.key === 'Escape' && dialog.querySelector('.select-pop')) {
            // The select's window listener handles this Escape first.
            event.preventDefault();
            event.stopPropagation();
            return;
        }
        if (event.key !== 'Tab') return;
        const controls = [...dialog.querySelectorAll('button, input, select, textarea, [tabindex]')]
            .filter(el => !el.matches(':disabled') && el.tabIndex >= 0 && el.getClientRects().length);
        if (!controls.length) return;
        const first = controls[0];
        const last = controls[controls.length - 1];
        if (event.shiftKey && document.activeElement === first) {
            event.preventDefault();
            last.focus();
        } else if (!event.shiftKey && document.activeElement === last) {
            event.preventDefault();
            first.focus();
        }
    });
});
