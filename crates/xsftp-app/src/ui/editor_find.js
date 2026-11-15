const [query, sensitive, step] = await dioxus.recv();
const input = document.getElementById('xsftp-editor-input');
const pre = document.getElementById('xsftp-editor-pre');
pre?.querySelectorAll('mark.editor-find-match').forEach(mark => mark.replaceWith(...mark.childNodes));
if (!input || !query) {
    if (input) {
        const last = input.xsftpFind;
        if (last?.text === input.value) input.setSelectionRange(last.start, last.end);
        delete input.xsftpFind;
    }
    dioxus.send([0, 0]); return;
}
const pattern = query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const regex = new RegExp(pattern, sensitive ? 'gu' : 'giu');
const text = input.value;
const matches = [];
let match;
while ((match = regex.exec(text))) matches.push([match.index, match.index + match[0].length]);
if (!matches.length) { delete input.xsftpFind; dioxus.send([0, 0]); return; }
let at;
const last = input.xsftpFind;
// Keep the search cursor when WebKit hides/resets a blurred textarea selection.
if (last?.text === text && last.query === query && last.sensitive === sensitive) {
    at = (last.at + Math.sign(step) + matches.length) % matches.length;
} else if (step < 0) {
    at = matches.length - 1;
    for (let i = matches.length - 1; i >= 0; i--) {
        if (matches[i][1] <= input.selectionStart) { at = i; break; }
    }
} else {
    const from = step > 0 ? input.selectionEnd : input.selectionStart;
    at = matches.findIndex(([start]) => start >= from);
    if (at < 0) at = 0;
}
const [start, end] = matches[at];
input.xsftpFind = {text, query, sensitive, at, start, end};
if (pre) {
    const walker = document.createTreeWalker(pre, NodeFilter.SHOW_TEXT);
    const range = document.createRange();
    let offset = 0, node, anchored = false;
    while ((node = walker.nextNode())) {
        const next = offset + node.length;
        if (!anchored && start < next) { range.setStart(node, start - offset); anchored = true; }
        if (anchored && end <= next) {
            range.setEnd(node, end - offset);
            const mark = document.createElement('mark');
            mark.className = 'editor-find-match';
            mark.append(range.extractContents()); range.insertNode(mark);
            break;
        }
        offset = next;
    }
}
const active = document.activeElement;
input.focus({preventScroll: true});
input.setSelectionRange(start, end);
const style = getComputedStyle(input);
const lineHeight = parseFloat(style.lineHeight);
const prefix = text.slice(0, start);
const line = prefix.split('\n').length - 1;
input.scrollTop = Math.max(0, line * lineHeight - input.clientHeight / 2 + parseFloat(style.paddingTop));
const canvas = document.createElement('canvas');
const ctx = canvas.getContext('2d');
if (ctx) {
    ctx.font = style.font;
    const column = prefix.slice(prefix.lastIndexOf('\n') + 1).replace(/\t/g, '    ');
    input.scrollLeft = Math.max(0, ctx.measureText(column).width - input.clientWidth / 2);
}
input.dispatchEvent(new Event('scroll'));
if (active && active !== input && active.isConnected) active.focus({preventScroll: true});
dioxus.send([at + 1, matches.length]);
