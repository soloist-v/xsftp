// Run with `node crates/dioxus-terminal/tests/interaction.cjs` after installing Playwright.
// Uses the real widget script and the host app's selection guard/CSS together.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const widget = fs.readFileSync(path.join(__dirname, '../src/widget.rs'), 'utf8');
const shell = fs.readFileSync(path.join(__dirname, '../../xsftp-app/src/ui/shell.rs'), 'utf8');
const appCss = fs.readFileSync(path.join(__dirname, '../../xsftp-app/assets/main.css'), 'utf8');
const script = widget.match(/const PAGE_SCRIPT: &str = r#"([\s\S]*?)"#;/)[1];
const css = widget.match(/const STYLE: &str = r"([\s\S]*?)";/)[1];
const guard = shell.match(/r#"\s*(if \(window\.__xsftpNoSelect\)[\s\S]*?)"#/)[1];

(async () => {
    const browser = await chromium.launch({
        headless: true,
        // Headless Chromium normally disables native scrollbar painting/hit testing.
        ignoreDefaultArgs: ['--hide-scrollbars'],
        ...(process.env.CHROMIUM_PATH ? { executablePath: process.env.CHROMIUM_PATH } : {}),
    });
    try {
        const page = await browser.newPage();
        await page.setContent(`
            <style>${appCss}\n${css}</style>
            <div class="app" data-scheme="dark" style="--bg:#1b1e24;--text:#e7ebf2;--muted:#9aa3b2;--accent:#6ea8fe">
                <div id="outside">File browser text</div>
                <div id="term-1" class="term" tabindex="-1" style="width:640px;height:300px;font:16px monospace;line-height:20px;background:rgb(14,16,28);color:rgb(220,224,236)">
                    <span id="term-probe-1" class="term-probe">0000000000000000</span>
                    <textarea id="term-input-1" class="term-input"></textarea>
                    <div id="term-scroll-1" class="term-scrollbar" role="scrollbar" tabindex="-1"
                         aria-label="Terminal history" aria-controls="term-screen-1" aria-orientation="vertical"
                         aria-valuemin="0" aria-valuemax="0" aria-valuenow="0" aria-disabled="true"
                         data-history="0" data-offset="0" data-line-height="20" data-scroll-seq="0"><div class="term-scroll-space"></div></div>
                    <div id="term-screen-1" class="term-screen">
                        <div class="term-row" data-term-row="0"><span id="line1">alpha terminal 中文 selection</span></div>
                        <div class="term-row" data-term-row="1"><span>second line</span></div>
                    </div>
                    <div class="term-menu" hidden>
                        <button id="copy" data-term-action="copy">Copy</button>
                        <button id="copy-all" data-term-action="copy" data-text="all terminal text">Copy all</button>
                        <button id="export" data-term-action="export">Export to file</button>
                        <button id="paste" data-term-action="paste">Paste</button>
                    </div>
                </div>
            </div>`);
        await page.evaluate(() => {
            window.messages = [];
            // RSX emits no indentation text between terminal rows.
            const screen = document.getElementById('term-screen-1');
            [...screen.childNodes].filter(node => node.nodeType === Node.TEXT_NODE).forEach(node => node.remove());
            // These calls are unavailable in affected WebViews; no action may depend on them.
            document.execCommand = () => { throw new Error('WebView clipboard denied'); };
            Object.defineProperty(navigator, 'clipboard', { value: {
                readText() { throw new Error('WebView clipboard denied'); },
                writeText() { throw new Error('WebView clipboard denied'); },
            }});
            window.dioxus = {
                recv: async () => 1,
                send: message => {
                    const rangeText = range => {
                        const lines = window.selectionFixtureLines.slice(range.start.row, range.end.row + 1);
                        return lines.map((line, i) => line.slice(i === 0 ? range.start.offset : 0,
                            i === lines.length - 1 ? range.end.offset : undefined)).join('\n');
                    };
                    if (message.t === 'copyrange') {
                        window.messages.push({ t: 'copy', text: rangeText(message) });
                    }
                    if (message.t === 'menu' && message.range) { message.selection = rangeText(message.range); }
                    window.messages.push(message);
                    if (message.t === 'menu') {
                        document.querySelector('.term-menu').hidden = false;
                        document.getElementById('copy').dataset.text = message.selection;
                    }
                    if (message.t === 'scroll') {
                        const acknowledge = () => {
                            const bar = document.getElementById('term-scroll-1');
                            bar.dataset.offset = message.offset;
                            bar.dataset.scrollSeq = message.seq;
                            bar.setAttribute('aria-valuenow', Number(bar.dataset.history) - message.offset);
                        };
                        if (window.scrollAckDelay) { setTimeout(acknowledge, window.scrollAckDelay); }
                        else { acknowledge(); }
                    }
                },
            };
        });
        await page.evaluate(`(() => { ${guard} })()`);
        await page.evaluate(`(async () => { ${script} })()`);
        const messages = type => page.evaluate(t => window.messages.filter(m => m.t === t), type);

        const outsideSelectable = await page.locator('#outside').evaluate(el =>
            el.dispatchEvent(new Event('selectstart', { bubbles: true, cancelable: true })));
        assert.equal(outsideSelectable, false, 'file-browser selection stays disabled');
        assert.equal(await page.locator('#line1').evaluate(el => getComputedStyle(el).userSelect), 'text');
        const box = await page.locator('#line1').boundingBox();
        await page.mouse.move(box.x + 1, box.y + box.height / 2);
        await page.mouse.down();
        await page.mouse.move(box.x + box.width - 1, box.y + box.height / 2, { steps: 12 });
        await page.mouse.up();
        const selected = await page.evaluate(() => window.getSelection().toString());
        assert.match(selected, /alpha terminal/);
        assert.equal((await messages('copy')).at(-1).text, selected, 'drag selection auto-copies');
        for (const shortcut of ['Control+Shift+C', 'Control+Insert', 'Control+C']) {
            const before = (await messages('copy')).length;
            await page.keyboard.press(shortcut);
            assert.equal((await messages('copy')).length, before + 1, shortcut);
            assert.equal((await messages('copy')).at(-1).text, selected);
        }

        await page.mouse.click(box.x + 30, box.y + box.height / 2, { button: 'right' });
        assert.equal((await messages('menu')).at(-1).selection, selected, 'right-click keeps selected text');
        assert.equal(await page.evaluate(() => window.getSelection().toString()), selected);
        await page.locator('#copy').click();
        assert.equal((await messages('copy')).at(-1).text, selected, 'menu copies captured selection');
        await page.locator('#copy-all').click();
        assert.equal((await messages('copy')).at(-1).text, 'all terminal text');
        const copiedBeforeExport = (await messages('copy')).length;
        const keysBeforeExport = (await messages('key')).length;
        await page.locator('#export').click();
        assert.deepEqual(await messages('export'), [{ t: 'export' }], 'export requests the host save dialog exactly once');
        assert.equal((await messages('copy')).length, copiedBeforeExport, 'export must not replace the clipboard');
        assert.equal((await messages('key')).length, keysBeforeExport, 'export must not type a shell command');
        await page.locator('#paste').click();
        assert.equal((await messages('paste')).length, 1, 'menu requests native clipboard exactly once');
        assert.equal(await page.evaluate(() => document.activeElement.id), 'term-input-1');
        await page.keyboard.press('Control+Shift+V');
        assert.equal((await messages('paste')).length, 2, 'paste shortcut uses native clipboard');

        const nativePaste = await page.evaluate(() => {
            const input = document.getElementById('term-input-1');
            const key = new KeyboardEvent('keydown', { key: 'Insert', shiftKey: true, bubbles: true, cancelable: true });
            input.dispatchEvent(key);
            const data = new DataTransfer();
            data.setData('text', '中文\nsecond line');
            input.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }));
            return { prevented: key.defaultPrevented, last: window.messages.at(-1) };
        });
        assert.equal(nativePaste.prevented, false, 'Shift+Insert keeps the native paste gesture');
        assert.deepEqual(nativePaste.last, { t: 'text', text: '中文\nsecond line', paste: true });
        assert.equal((await messages('paste')).length, 2, 'native paste is not duplicated');
        await page.evaluate(() => window.getSelection().removeAllRanges());
        await page.keyboard.press('Control+C');
        const interrupt = (await messages('key')).at(-1);
        assert.deepEqual({ ...interrupt, key: interrupt.key.toLowerCase() }, {
            t: 'key', key: 'c', ctrl: true, alt: false, shift: false,
        }, 'Ctrl+C without selection still interrupts the shell');

        // Native scrollbar -> the vt100 view, with the same metadata the Rust
        // widget renders. Its offset acknowledgement must not cause an echo loop.
        const bar = page.locator('#term-scroll-1');
        const settle = () => page.evaluate(() => new Promise(resolve =>
            requestAnimationFrame(() => requestAnimationFrame(resolve))));
        const state = async (history, offset) => {
            await page.evaluate(({ history, offset }) => {
                const bar = document.getElementById('term-scroll-1');
                bar.dataset.history = history;
                bar.dataset.offset = offset;
                bar.setAttribute('aria-disabled', history === 0);
                bar.setAttribute('aria-valuemax', history);
                bar.setAttribute('aria-valuenow', history - offset);
                bar.tabIndex = history > 0 ? 0 : -1;
            }, { history, offset });
            await settle();
        };
        const position = () => bar.evaluate(el => ({ top: el.scrollTop, max: el.scrollHeight - el.clientHeight }));
        await page.locator('.term-menu').evaluate(el => { el.hidden = true; });
        // Recycle the same DOM rows like a virtualized renderer. Selections must
        // stay with buffer rows, even when they leave the visible viewport.
        const view = async (top, replace = false) => {
            await page.evaluate(({ top, replace }) => {
                const lines = ['unselected first row', '选中🙂 alpha colored tail', 'second selected 中文 row',
                    'duplicate identical row', 'duplicate identical row', 'unselected row five',
                    'unselected row six', 'unselected row seven', 'unselected row eight'];
                window.selectionFixtureLines = lines;
                const screen = document.getElementById('term-screen-1');
                if (replace) { screen.replaceChildren(); }
                while (screen.children.length < 3) { screen.appendChild(document.createElement('div')); }
                [...screen.children].forEach((row, index) => {
                    row.className = 'term-row';
                    row.style.height = '20px';
                    row.dataset.termRow = top + index;
                    const first = document.createElement('span'), last = document.createElement('span');
                    first.textContent = lines[top + index].slice(0, 10);
                    last.textContent = lines[top + index].slice(10);
                    last.style.color = '#6ea8fe';
                    row.replaceChildren(first, last);
                });
                const bar = document.getElementById('term-scroll-1');
                bar.dataset.history = lines.length - 3;
                bar.dataset.offset = lines.length - 3 - top;
                bar.setAttribute('aria-disabled', 'false');
                bar.tabIndex = 0;
            }, { top, replace });
            await settle();
        };
        const selectRows = async (start, end, backwards = false) => {
            return page.evaluate(({ start, end, backwards }) => {
                const screen = document.getElementById('term-screen-1');
                const first = screen.querySelector(`[data-term-row="${start}"] span`).firstChild;
                const last = screen.querySelector(`[data-term-row="${end}"] span:last-child`).firstChild;
                const selection = window.getSelection();
                selection.removeAllRanges();
                if (backwards) { selection.setBaseAndExtent(last, 5, first, 1); }
                else { selection.setBaseAndExtent(first, 1, last, 5); }
                const text = selection.toString();
                screen.dispatchEvent(new MouseEvent('mouseup', { button: 0, bubbles: true }));
                return text;
            }, { start, end, backwards });
        };
        await page.locator('#term-1').focus();
        for (const backwards of [false, true]) {
            await view(0);
            const original = await selectRows(1, 2, backwards);
            assert.ok(original.includes('🙂'), 'selection spans Unicode and colored runs');
            assert.equal((await messages('copy')).at(-1).text, original);
            await view(1);
            assert.equal(await page.evaluate(() => window.getSelection().toString()), original,
                'a moved selection must still highlight the original text');
            await view(2);
            const clipped = await page.evaluate(() => window.getSelection().toString());
            assert.ok(clipped.length < original.length && original.endsWith(clipped), 'only visible selected text is highlighted');
            await page.keyboard.press('Control+Shift+C');
            assert.equal((await messages('copy')).at(-1).text, original, 'copy keeps the complete selection when clipped');
            await view(5);
            assert.equal(await page.evaluate(() => window.getSelection().toString()), '', 'offscreen text must not select unrelated visible rows');
            const keys = (await messages('key')).length;
            await page.keyboard.press('Control+C');
            assert.equal((await messages('copy')).at(-1).text, original, 'an offscreen selection remains copyable');
            assert.equal((await messages('key')).length, keys, 'copying an offscreen selection must not interrupt the shell');
            await bar.focus();
            const beforeCopy = (await messages('copy')).length;
            await page.keyboard.press('Control+C');
            assert.equal((await messages('copy')).length, beforeCopy + 1, 'copy must also work while the scrollbar has keyboard focus');
            assert.equal((await messages('copy')).at(-1).text, original);
            await page.locator('#term-1').focus();
            await page.locator('#term-1').click({ position: { x: 30, y: 30 }, button: 'right' });
            assert.equal((await messages('menu')).at(-1).selection, original, 'context-menu copy also uses the original selection');
            await page.locator('.term-menu').evaluate(el => { el.hidden = true; });
            await view(1);
            assert.equal(await page.evaluate(() => window.getSelection().toString()), original, 'returning restores the full highlight');
        }
        // Keep the real left button down while the virtual viewport jumps far
        // enough to skip rows. The browser range alone no longer holds the anchor.
        for (const { upwards, replace, move } of [
            { upwards: true, replace: false, move: true },
            { upwards: false, replace: false, move: true },
            { upwards: true, replace: true, move: false },
            { upwards: false, replace: true, move: false },
        ]) {
            await page.evaluate(fallback => {
                window.caretPositionApi ??= document.caretPositionFromPoint?.bind(document);
                // Linux WebKit uses the older caretRangeFromPoint API.
                document.caretPositionFromPoint = fallback ? undefined : window.caretPositionApi;
            }, replace);
            await view(upwards ? 5 : 0, replace);
            const start = await page.locator(`[data-term-row="${upwards ? 6 : 1}"]`).boundingBox();
            await page.mouse.move(start.x + 10, start.y + 10);
            await page.mouse.down();
            await page.mouse.move(start.x + 60, start.y + 10, { steps: 4 });
            const anchor = await page.evaluate(() => {
                const selection = window.getSelection(), row = selection.anchorNode.parentElement.closest('.term-row');
                const prefix = document.createRange();
                prefix.selectNodeContents(row);
                prefix.setEnd(selection.anchorNode, selection.anchorOffset);
                return { row: Number(row.dataset.termRow), offset: prefix.toString().length };
            });
            const copiesBeforeDragScroll = (await messages('copy')).length;
            await page.mouse.wheel(0, upwards ? -120 : 120);
            await view(upwards ? 0 : 5, replace);
            assert.notEqual(await page.evaluate(() => window.getSelection().toString()), '',
                'drag highlight survives a redraw before the button is released');
            if (move) { await page.mouse.move(start.x + 75, start.y + 10, { steps: 2 }); }
            await page.mouse.up();
            await settle();
            const copied = (await messages('copy')).at(-1)?.text;
            assert.equal((await messages('copy')).length, copiesBeforeDragScroll + 1,
                'releasing after drag-scroll copies exactly once');
            assert.ok(copied.includes('second selected 中文 row\nduplicate identical row\nduplicate identical row\nunselected row five'),
                'drag-scroll includes the original anchor and rows that skipped the viewport');
            const range = (await messages('copyrange')).at(-1);
            assert.deepEqual(upwards ? range.end : range.start, anchor,
                'the initial anchor survives both recycled and removed DOM rows');
            const beforeShortcut = (await messages('copy')).length;
            await page.keyboard.press('Control+C');
            assert.equal((await messages('copy')).length, beforeShortcut + 1, 'the completed drag-scroll selection remains copyable');
            assert.equal((await messages('copy')).at(-1).text, copied);
            await page.locator('#term-1').click({ button: 'right', position: { x: 40, y: 30 } });
            assert.equal((await messages('menu')).at(-1).selection, copied, 'context menu keeps the complete drag-scroll selection');
            await page.locator('.term-menu').evaluate(el => { el.hidden = true; });
        }
        await view(2);
        await selectRows(3, 3);
        await view(3);
        assert.equal(await page.evaluate(() => window.getSelection().anchorNode.parentElement.closest('.term-row').dataset.termRow), '3',
            'identical text on another row must not steal the selection');
        await page.evaluate(() => {
            document.querySelector('[data-term-row="3"] span').textContent = 'rewritten content';
        });
        await settle();
        assert.equal(await page.evaluate(() => window.getSelection().toString()), '', 'overwriting selected content invalidates its highlight');
        const copies = (await messages('copy')).length;
        await page.keyboard.press('Control+C');
        assert.equal((await messages('copy')).length, copies);
        assert.equal((await messages('key')).at(-1).ctrl, true, 'without an active selection Ctrl+C interrupts again');
        await state(0, 0);
        assert.deepEqual(await position(), { top: 0, max: 0 }, 'no phantom history in an empty buffer');
        const resizeCount = (await messages('size')).length;
        await state(100, 0);
        assert.deepEqual(await position(), { top: 2000, max: 2000 }, 'the live screen starts at the bottom');
        assert.equal((await messages('scroll')).length, 0, 'rendering history must not send a scroll request');
        await state(101, 0);
        assert.deepEqual(await position(), { top: 2020, max: 2020 }, 'new output follows at the bottom');
        await state(100, 60);
        assert.equal((await position()).top, 800);
        await state(101, 61);
        assert.equal((await position()).top, 800, 'new output preserves a historical view');
        assert.equal((await messages('size')).length, resizeCount, 'growing history must not resize the PTY');
        assert.equal((await messages('scroll')).length, 0, 'output/scrollback synchronization cannot echo');
        await page.evaluate(async () => {
            const bar = document.getElementById('term-scroll-1');
            for (let history = 110; history <= 120; history++) {
                bar.dataset.history = history;
                bar.dataset.offset = 0;
                await new Promise(requestAnimationFrame);
            }
        });
        await settle();
        assert.deepEqual(await position(), { top: 2400, max: 2400 }, 'bursts of output stay at the live edge');
        assert.equal((await messages('scroll')).length, 0, 'burst updates cannot become user input');

        await state(100, 0);
        await page.evaluate(() => { window.scrollAckDelay = 40; });
        const rectangle = await bar.boundingBox();
        const copyCount = (await messages('copy')).length;
        const keyCount = (await messages('key')).length;
        await page.mouse.move(rectangle.x + rectangle.width / 2, rectangle.y + rectangle.height - 18);
        await page.mouse.down();
        await page.mouse.move(rectangle.x + rectangle.width / 2, rectangle.y + rectangle.height / 3, { steps: 12 });
        await page.mouse.up();
        await page.waitForFunction(() => Number(document.getElementById('term-scroll-1').dataset.offset) > 0);
        await page.waitForFunction(() => {
            const latest = window.messages.filter(message => message.t === 'scroll').at(-1);
            return latest && Number(document.getElementById('term-scroll-1').dataset.scrollSeq) === latest.seq;
        });
        assert.ok((await messages('scroll')).at(-1).offset > 0, 'dragging the native thumb requests history');
        assert.equal((await messages('copy')).length, copyCount, 'dragging a scrollbar must not auto-copy text');
        assert.equal((await messages('key')).length, keyCount, 'dragging must not type into the remote shell');

        await state(100, 0);
        await page.mouse.click(rectangle.x + rectangle.width / 2, rectangle.y + 30);
        await page.waitForFunction(() => Number(document.getElementById('term-scroll-1').dataset.offset) > 0);
        await page.waitForTimeout(250);
        assert.ok((await messages('scroll')).at(-1).offset > 0, 'clicking the native track pages through history');

        await state(100, 0);
        const wheelCount = (await messages('wheel')).length;
        await page.mouse.move(rectangle.x + rectangle.width / 2, rectangle.y + rectangle.height / 2);
        await page.mouse.wheel(0, -120);
        await page.waitForFunction(() => Number(document.getElementById('term-scroll-1').dataset.offset) > 0);
        assert.equal((await messages('wheel')).length, wheelCount, 'wheel on the scrollbar must not scroll twice');
        await bar.focus();
        await page.keyboard.press('Home');
        await page.waitForFunction(() => Number(document.getElementById('term-scroll-1').dataset.offset) === 100);
        await page.keyboard.press('End');
        await page.waitForFunction(() => Number(document.getElementById('term-scroll-1').dataset.offset) === 0);
        assert.equal((await messages('key')).length, keyCount, 'scrollbar navigation is local');

        const requests = (await messages('scroll')).length;
        await state(5000, 2500);
        await page.locator('#term-1').evaluate(el => { el.style.height = '220px'; });
        await page.waitForTimeout(180);
        assert.deepEqual(await position(), { top: 50000, max: 100000 }, 'resizing keeps the position and full 5000-row range');
        await state(0, 0);
        assert.deepEqual(await position(), { top: 0, max: 0 }, 'an alternate screen has no local scrollbar history');
        assert.equal(await page.evaluate(() => document.activeElement.id), 'term-input-1', 'an inactive scrollbar releases keyboard focus');
        await state(100, 0);
        assert.equal((await messages('scroll')).length, requests, 'resize, alternate screen and live updates cannot echo');

        if (process.env.XSFTP_SCREENSHOT_DIR) {
            fs.mkdirSync(process.env.XSFTP_SCREENSHOT_DIR, { recursive: true });
            await page.locator('#term-1').evaluate(el => { el.style.height = '300px'; });
            await state(100, 45);
            await page.locator('#term-1').screenshot({ path: path.join(process.env.XSFTP_SCREENSHOT_DIR, 'dark.png') });
            await page.evaluate(() => {
                document.querySelector('.app').dataset.scheme = 'light';
                Object.assign(document.getElementById('term-1').style, { background: 'white', color: 'rgb(30,30,30)' });
            });
            await page.locator('#term-1').screenshot({ path: path.join(process.env.XSFTP_SCREENSHOT_DIR, 'light.png') });
        }
        console.log('PASS: held-button drag-scroll in both directions with recycled/removed rows, complete cross-viewport copy, anchored Unicode/multiline selection, clipped/offscreen restoration, duplicate/rewritten rows, clipboard/menu/keyboard input and native scrollbar synchronization');
    } finally {
        await browser.close();
    }
})().catch(error => { console.error(error); process.exitCode = 1; });
