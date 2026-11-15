const action = await dioxus.recv();
const input = document.getElementById('xsftp-editor-input');
if (!input) return false;
const before = input.value;
// WebKit can collapse the selection when the menu button takes focus.
const selected = input.xsftpContextSelection;
delete input.xsftpContextSelection;
const selection = selected?.value === before ? selected : {
    start: input.selectionStart, end: input.selectionEnd, direction: input.selectionDirection
};
const {start, end, direction} = selection;
const focus = () => {
    input.focus({preventScroll: true});
    input.setSelectionRange(start, end, direction);
};
const replace = text => {
    if (!input.isConnected || input.readOnly || input.value !== before) return false;
    focus();
    // Browser editing commands preserve the textarea's native undo history.
    if (!document.execCommand('insertText', false, text)) {
        input.setRangeText(text, start, end, 'end');
    }
    // Some WebViews emit input before the editing command has fully finished.
    input.dispatchEvent(new Event('input', {bubbles: true}));
    return true;
};
switch (action) {
    case 'select-all':
        input.focus({preventScroll: true});
        input.select();
        return true;
    case 'undo':
    case 'redo':
        if (input.readOnly) return false;
        focus();
        const changed = document.execCommand(action);
        if (changed) input.dispatchEvent(new Event('input', {bubbles: true}));
        return changed;
    case 'copy':
    case 'cut': {
        const selected = before.slice(start, end);
        dioxus.send(selected);
        const written = await dioxus.recv();
        if (!written || !input.isConnected) return false;
        if (action === 'cut') return replace('');
        if (input.value === before) focus();
        return true;
    }
    case 'paste': {
        const text = await dioxus.recv();
        if (text === null || text === '') return false;
        return replace(text);
    }
}
return false;
