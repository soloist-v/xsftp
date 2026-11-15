use std::any::Any;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dioxus::dioxus_core::{AttributeValue, ElementId, Mutation};
use dioxus::html::geometry::Coordinates;
use dioxus::html::{Code, Location, Modifiers, SerializedFormData, SerializedHtmlEventConverter, SerializedKeyboardData, SerializedMouseData};
use dioxus::prelude::*;
use xsftp_core::{Core, TabModel, LOCAL_SESSION_ID};

use super::*;
use crate::runtime::{install_core, runtime};

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tab(window_id: &str, id: &str, kind: &str, path: &str, active: bool) -> TabModel {
    TabModel {
        id: id.into(),
        window_id: window_id.into(),
        kind: kind.into(),
        session_id: Some(LOCAL_SESSION_ID.into()),
        path: Some(path.into()),
        active,
        pane: "0".into(),
        sort_index: 0,
    }
}

fn attribute(edits: &[Mutation], name: &str, text: &str) -> Option<ElementId> {
    edits.iter().find_map(|edit| match edit {
        Mutation::SetAttribute {
            name: found,
            value: AttributeValue::Text(value),
            id,
            ..
        } if *found == name && value == text => Some(*id),
        _ => None,
    })
}

fn render(dom: &mut VirtualDom) -> Vec<Mutation> {
    // The second pass applies state changes queued by effects after the first.
    let mut edits = dom.render_immediate_to_vec().edits;
    edits.extend(dom.render_immediate_to_vec().edits);
    edits
}

fn until(dom: &mut VirtualDom, ready: impl Fn(&[Mutation]) -> bool) -> Vec<Mutation> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut edits = Vec::new();
    loop {
        edits.extend(render(dom));
        if ready(&edits) {
            return edits;
        }
        assert!(
            Instant::now() < deadline,
            "UI did not reach the expected state"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn activate(dom: &mut VirtualDom, shell: Shell, id: &str) -> Vec<Mutation> {
    dom.in_scope(ScopeId::APP, || activate_tab(shell, id));
    render(dom)
}

fn assert_browser_retained(edits: &[Mutation], selected_row: ElementId) {
    assert!(
        edits.iter().all(|edit| !matches!(
            edit,
            Mutation::SetAttribute {
                name: "data-xsftp-files",
                ..
            }
        )),
        "switching tabs recreated a file browser"
    );
    assert!(
        edits.iter().all(|edit| !matches!(edit,
            Mutation::SetAttribute { name: "class", value: AttributeValue::Text(value), id, .. }
                if *id == selected_row && value == "row"
        )),
        "switching tabs cleared the selected row"
    );
}

#[test]
fn pane_interactions_retain_browser_state_and_follow_mouse_focus() {
    // Use real local directory requests with the production ShellView and
    // FileBrowser components; no SSH server or graphical desktop is needed.
    let test_dir = TestDir(std::env::temp_dir().join(format!(
        "xsftp-tab-test-{}-{}",
        std::process::id(),
        new_tab_id()
    )));
    let first = test_dir.0.join("first");
    let second = test_dir.0.join("second");
    let child = first.join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let selected_file = first.join("selected.txt").to_string_lossy().into_owned();
    let background_file = second.join("background.txt").to_string_lossy().into_owned();
    let child_file = child.join("child.txt").to_string_lossy().into_owned();
    for file in [&selected_file, &background_file, &child_file] {
        std::fs::write(file, b"test").unwrap();
    }
    let services = runtime()
        .block_on(Core::start(test_dir.0.join("data")))
        .unwrap();
    let window = runtime().block_on(services.windows()).unwrap().remove(0);
    let first_path = first.to_string_lossy().into_owned();
    let second_path = second.to_string_lossy().into_owned();
    let tabs = vec![
        tab(&window.id, "first", TAB_BROWSER, &first_path, true),
        tab(&window.id, "second", TAB_BROWSER, &second_path, false),
        tab(&window.id, "terminal", TAB_TERMINAL, &first_path, false),
    ];
    runtime()
        .block_on(services.save_tabs(&window.id, &tabs))
        .unwrap();
    install_core(services);
    dioxus::html::set_event_converter(Box::new(SerializedHtmlEventConverter));
    let mut dom = VirtualDom::new_with_props(
        ShellView,
        ShellViewProps {
            window_id: window.id,
        },
    );
    let initial = dom.rebuild_to_vec().edits;
    let mut shell = dom.in_scope(ScopeId::APP, consume_context::<Shell>);
    let loaded = until(&mut dom, |edits| {
        attribute(edits, "data-xsftp-row", &selected_file).is_some()
    });
    let row = attribute(&loaded, "data-xsftp-row", &selected_file).unwrap();
    assert_cancelled_reads_do_not_apply(&mut dom);
    assert!(
        attribute(&loaded, "data-xsftp-row", &background_file).is_none(),
        "unvisited tabs must not load early"
    );

    let event = Event::new(
        Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>,
        true,
    );
    dom.runtime().handle_event("click", event, row);
    assert_eq!(
        attribute(&render(&mut dom), "class", "row selected"),
        Some(row)
    );

    let list = attribute(&loaded, "data-xsftp-files", "first").unwrap();
    let input = attribute(&loaded, "value", &first_path).unwrap();
    let directory = attribute(&loaded, "data-xsftp-row", &child.to_string_lossy()).unwrap();
    for command in [Modifiers::CONTROL, Modifiers::META] {
        click_element(&mut dom, list);
        // Typing in the address box, plain A and AltGr+A must not select files.
        for (target, modifiers) in [(input, command), (list, Modifiers::empty()), (list, command | Modifiers::ALT)] {
            let untouched = select_all_key(&mut dom, target, modifiers);
            assert!(attribute(&untouched, "class", "row selected").is_none());
        }
        let selected = select_all_key(&mut dom, list, command);
        for target in [row, directory] {
            assert!(selected.iter().any(|edit| matches!(edit,
                Mutation::SetAttribute { name: "class", value: AttributeValue::Text(value), id, .. }
                    if *id == target && value == "row selected"
            )), "Ctrl/Cmd+A must select both files and directories");
        }
        let repeated = select_all_key(&mut dom, list, command);
        assert!(attribute(&repeated, "class", "row").is_none(), "select all must not toggle the selection off");
    }

    for _ in 0..5 {
        assert_browser_retained(&activate(&mut dom, shell, "terminal"), row);
        assert_browser_retained(&activate(&mut dom, shell, "first"), row);
    }
    let refreshed_file = first.join("refreshed.txt").to_string_lossy().into_owned();
    std::fs::write(&refreshed_file, b"refresh").unwrap();
    dom.in_scope(ScopeId::APP, || {
        reload_browsers(shell, ReloadScope::Tab("first".into()))
    });
    until(&mut dom, |edits| {
        attribute(edits, "data-xsftp-row", &refreshed_file).is_some()
    });

    activate(&mut dom, shell, "terminal");
    let updated_file = first
        .join("updated-while-hidden.txt")
        .to_string_lossy()
        .into_owned();
    std::fs::write(&updated_file, b"update").unwrap();
    dom.in_scope(ScopeId::APP, || {
        reload_browsers(
            shell,
            ReloadScope::Dirs(vec![(LOCAL_SESSION_ID.into(), first_path.clone())]),
        )
    });
    until(&mut dom, |edits| {
        attribute(edits, "data-xsftp-row", &updated_file).is_some()
    });
    assert_browser_retained(&activate(&mut dom, shell, "first"), row);

    let mut opened = activate(&mut dom, shell, "second");
    if attribute(&opened, "data-xsftp-row", &background_file).is_none() {
        opened.extend(until(&mut dom, |edits| {
            attribute(edits, "data-xsftp-row", &background_file).is_some()
        }));
    }
    assert!(attribute(&opened, "data-xsftp-row", &background_file).is_some());
    let second_list = attribute(&loaded, "data-xsftp-files", "second").unwrap();
    let selected = select_all_key(&mut dom, second_list, Modifiers::CONTROL);
    assert!(attribute(&selected, "class", "row selected").is_some());
    assert_browser_retained(&selected, row);
    assert_browser_retained(&activate(&mut dom, shell, "first"), row);

    // A different path still mounts and loads a fresh directory.
    dom.in_scope(ScopeId::APP, || {
        shell.tabs.with_mut(|tabs| {
            tabs.iter_mut().find(|tab| tab.id == "first").unwrap().path =
                Some(child.to_string_lossy().into_owned());
        })
    });
    until(&mut dom, |edits| {
        attribute(edits, "data-xsftp-row", &child_file).is_some()
    });
    dom.in_scope(ScopeId::APP, || close_tab(shell, "first"));
    render(&mut dom);
    assert!(shell.tabs.peek().iter().all(|tab| tab.id != "first"));
    assert!(!shell.views.peek().contains_key("first"));

    assert_pane_focus_follows_mouse(
        &mut dom,
        shell,
        [&first_path, &second_path, &child.to_string_lossy()],
        [&selected_file, &background_file, &child_file],
    );
    assert_external_file_drops(&mut dom, shell, &test_dir.0);
    assert_editor_actions(&mut dom, shell);
    assert_session_manager_flow(&mut dom, shell, &initial);
}

fn assert_cancelled_reads_do_not_apply(dom: &mut VirtualDom) {
    use std::cell::Cell;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use super::super::state::spawn_core_cancellable;

    let applied = Rc::new(Cell::new(None));
    let target = Rc::clone(&applied);
    let finished = Arc::new(AtomicBool::new(false));
    let ready = Arc::clone(&finished);
    let old = dom.in_scope(ScopeId::APP, || spawn_core_cancellable(async move {
        ready.store(true, Ordering::Release);
        7u8
    }, move |result| target.set(Some(result))));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !finished.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    // The result can already be queued when the user starts a newer refresh.
    old.cancel();
    render(dom);
    assert_eq!(applied.get(), None);

    struct WorkDropped(Arc<AtomicBool>);
    impl Drop for WorkDropped {
        fn drop(&mut self) { self.0.store(true, Ordering::Release); }
    }
    let started = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let begin = Arc::clone(&started);
    let end = Arc::clone(&dropped);
    let pending = dom.in_scope(ScopeId::APP, || spawn_core_cancellable(async move {
        let _guard = WorkDropped(end);
        begin.store(true, Ordering::Release);
        std::future::pending::<u8>().await
    }, |_| panic!("cancelled request reached the UI")));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !started.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    pending.cancel();
    while !dropped.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }

    let target = Rc::clone(&applied);
    dom.in_scope(ScopeId::APP, || spawn_core_cancellable(async { 9u8 }, move |value| target.set(Some(value))));
    until(dom, |_| applied.get() == Some(9));
}

fn assert_editor_actions(dom: &mut VirtualDom, mut shell: Shell) {
    dom.in_scope(ScopeId::APP, || shell.editor.set(Some(super::super::state::EditorDoc {
        session_id: LOCAL_SESSION_ID.into(), listing_dir: "/tmp".into(), path: "/tmp/editor 中文.txt".into(),
        name: "editor 中文.txt".into(), text: "hello\nhello world\n".into(),
    })));
    let editor = render(dom);
    assert!(attribute(&editor, "aria-label", t("browser.copy_path")).is_some());
    let maximize = attribute(&editor, "title", t("editor.fullscreen")).unwrap();
    let full = click_element(dom, maximize);
    assert!(attribute(&full, "class", "editor-window maximized").is_some());
    assert!(attribute(&full, "style", "position: absolute; left: 0px; top: 0px; width: 100%; height: 100%;").is_some());
    click_element(dom, maximize);

    let input = editor.iter().find_map(|edit| match edit {
        Mutation::NewEventListener { name, id } if name == "contextmenu" => Some(*id),
        _ => None,
    }).unwrap();
    let event = Event::new(Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>, true);
    dom.runtime().handle_event("contextmenu", event, input);
    let menu = render(dom);
    for command in ["undo", "redo", "cut", "copy", "paste", "select-all", "find"] {
        assert!(attribute(&menu, "data-editor-command", command).is_some());
    }
    let find = attribute(&menu, "data-editor-command", "find").unwrap();
    let searched = click_element(dom, find);
    assert!(attribute(&searched, "aria-label", t("editor.find")).is_some());
    assert!(attribute(&searched, "aria-label", t("editor.find_previous")).is_some());
    assert!(attribute(&searched, "aria-label", t("editor.find_next")).is_some());
    let closed = click_button(dom, &searched, t("editor.find_close"));
    assert!(closed.iter().any(|mutation| matches!(mutation, Mutation::Remove { .. } | Mutation::ReplaceWith { .. })));
    dom.in_scope(ScopeId::APP, || shell.editor.set(None));
    render(dom);
}

fn assert_external_file_drops(dom: &mut VirtualDom, mut shell: Shell, root: &std::path::Path) {
    use dioxus::html::{SerializedDataTransfer, SerializedDragData, SerializedFileData};

    let source = root.join("external source");
    let left = root.join("drop-left");
    let right = root.join("drop-right");
    let child = left.join("target folder");
    for directory in [&source, &child, &right] { std::fs::create_dir_all(directory).unwrap(); }
    let first = source.join("文件 with spaces.txt");
    let second = source.join("another.txt");
    std::fs::write(&first, b"first drop").unwrap();
    std::fs::write(&second, b"second drop").unwrap();
    let window = shell.window_id.peek().clone();
    let mut right_tab = tab(&window, "drop-right", TAB_BROWSER, &right.to_string_lossy(), true);
    right_tab.pane = "1".into();
    dom.in_scope(ScopeId::APP, || {
        shell.tabs.set(vec![tab(&window, "drop-left", TAB_BROWSER, &left.to_string_lossy(), true), right_tab]);
        shell.focus.set("1".into());
    });
    let loaded = until(dom, |edits| attribute(edits, "data-xsftp-row", &child.to_string_lossy()).is_some());
    let folder = attribute(&loaded, "data-xsftp-row", &child.to_string_lossy()).unwrap();
    let list = attribute(&loaded, "data-xsftp-files", "drop-right").unwrap();
    let drag_event = |paths: &[PathBuf]| {
        let data = SerializedDragData {
            mouse: Default::default(),
            data_transfer: SerializedDataTransfer {
                files: paths.iter().map(|path| SerializedFileData { path: path.clone(), ..SerializedFileData::empty() }).collect(),
                items: vec![], effect_allowed: "copy".into(), drop_effect: "copy".into(),
            },
        };
        Event::new(Rc::new(PlatformEventData::new(Box::new(data))) as Rc<dyn Any>, true)
    };
    // A zero-coordinate desktop drop uses the directory row's destination and
    // stops bubbling before the list can schedule a second copy.
    dom.runtime().handle_event("dragover", drag_event(std::slice::from_ref(&first)), folder);
    assert!(attribute(&render(dom), "class", "row external-drop-target").is_some());
    dom.runtime().handle_event("drop", drag_event(std::slice::from_ref(&first)), folder);
    assert_eq!(shell.focus.peek().as_str(), "0");
    let nested = child.join(first.file_name().unwrap());
    until(dom, |_| nested.exists());
    assert_eq!(std::fs::read(&nested).unwrap(), b"first drop");
    assert!(!left.join(first.file_name().unwrap()).exists(), "directory drop must not also copy into the parent");

    dom.runtime().handle_event("drop", drag_event(&[first.clone(), second.clone()]), list);
    let copies = [right.join(first.file_name().unwrap()), right.join(second.file_name().unwrap())];
    until(dom, |_| copies.iter().all(|path| path.exists()));
    assert_eq!(shell.focus.peek().as_str(), "1");
    assert_eq!(std::fs::read(&copies[1]).unwrap(), b"second drop");
    assert!(first.exists() && second.exists());
    let count = core().tasks().len();
    dom.runtime().handle_event("drop", drag_event(&[]), list);
    render(dom);
    assert_eq!(core().tasks().len(), count, "text and empty drops must not create transfers");
}

fn click_button(dom: &mut VirtualDom, edits: &[Mutation], label: &str) -> Vec<Mutation> {
    let id = attribute(edits, "aria-label", label).unwrap_or_else(|| panic!("missing button: {label}"));
    click_element(dom, id)
}

fn click_element(dom: &mut VirtualDom, id: ElementId) -> Vec<Mutation> {
    let event = Event::new(
        Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>,
        true,
    );
    dom.runtime().handle_event("click", event, id);
    render(dom)
}

fn select_all_key(dom: &mut VirtualDom, target: ElementId, modifiers: Modifiers) -> Vec<Mutation> {
    let event = Event::new(
        Rc::new(PlatformEventData::new(Box::new(SerializedKeyboardData::new(
            Key::Character("a".into()), Code::KeyA, Location::Standard, false, modifiers, false,
        )))) as Rc<dyn Any>, true,
    );
    dom.runtime().handle_event("keydown", event, target);
    render(dom)
}

fn is_disabled(edits: &[Mutation], target: ElementId) -> bool {
    edits.iter().any(|edit| matches!(edit,
        Mutation::SetAttribute { name: "disabled", value: AttributeValue::Bool(true), id, .. }
            if *id == target
    ))
}

fn fill_field(dom: &mut VirtualDom, edits: &[Mutation], label: &str, value: &str) {
    let id = attribute(edits, "aria-label", label).unwrap_or_else(|| panic!("missing field: {label}"));
    let event = Event::new(
        Rc::new(PlatformEventData::new(Box::new(SerializedFormData::new(value.into(), vec![])))) as Rc<dyn Any>,
        true,
    );
    dom.runtime().handle_event("input", event, id);
    render(dom);
}

fn submit_form(dom: &mut VirtualDom, edits: &[Mutation]) {
    let id = edits.iter().find_map(|edit| match edit {
        Mutation::NewEventListener { name, id } if name == "submit" => Some(*id),
        _ => None,
    }).expect("session form");
    let event = Event::new(
        Rc::new(PlatformEventData::new(Box::new(SerializedFormData::new(String::new(), vec![])))) as Rc<dyn Any>,
        true,
    );
    dom.runtime().handle_event("submit", event, id);
}

fn assert_session_manager_flow(dom: &mut VirtualDom, mut shell: Shell, initial: &[Mutation]) {
    use xsftp_core::{NewSession, AUTH_PASSWORD, PROTOCOL_FTP, PROTOCOL_SFTP};

    let remote = NewSession {
        name: "dialog-ssh".into(), protocol: PROTOCOL_SFTP.into(), host: Some("127.0.0.1".into()),
        port: Some(1), username: Some("tester".into()), auth_kind: AUTH_PASSWORD.into(),
        key_path: None, secret: None, ftp_passive: true, ftp_explicit_tls: false, home_dir: "~/deploy".into(),
    };
    let ssh_id = runtime().block_on(core().save_session(None, remote.clone())).unwrap();
    let ftp_id = runtime().block_on(core().save_session(None, NewSession {
        name: "dialog-ftp".into(), protocol: PROTOCOL_FTP.into(), ..remote
    })).unwrap();
    let sessions = runtime().block_on(core().sessions()).unwrap();
    dom.in_scope(ScopeId::APP, || shell.sessions.set(sessions));
    render(dom);
    let before_tabs = shell.tabs.peek().clone();
    let pane = shell.focus.peek().clone();

    // The title-bar button opens one dialog without disturbing any browser tab.
    let mut list = click_button(dom, initial, t("menu.sessions"));
    assert!(*shell.session_manager.peek());
    assert_eq!(*shell.tabs.peek(), before_tabs);
    assert!(attribute(&list, "aria-label", "打开终端 dialog-ssh").is_some());
    assert!(attribute(&list, "aria-label", "打开终端 dialog-ftp").is_none());
    assert!(attribute(&list, "aria-label", "打开终端 本地").is_none());
    let down = attribute(&list, "aria-label", "下移 dialog-ssh").unwrap();
    let delete = attribute(&list, "aria-label", "删除会话 dialog-ftp").unwrap();
    let local = attribute(&list, "aria-label", "浏览文件 本地").unwrap();
    let overlay = list.iter().find_map(|edit| match edit {
        Mutation::NewEventListener { name, id } if name == "keydown" => Some(*id),
        _ => None,
    }).expect("dialog keyboard handler");

    let form = click_button(dom, &list, t("sessions.new"));
    assert!(attribute(&form, "aria-label", t("sessions.back")).is_some());
    assert!(form.iter().all(|edit| !matches!(edit, Mutation::Remove { id } if *id == overlay)));
    fill_field(dom, &form, t("sessions.name"), "created-in-dialog");
    fill_field(dom, &form, t("sessions.host"), "127.0.0.1");
    fill_field(dom, &form, t("sessions.username"), "tester");
    fill_field(dom, &form, t("sessions.home"), "~/workspace");
    submit_form(dom, &form);
    list = until(dom, |edits| attribute(edits, "aria-label", "浏览文件 created-in-dialog").is_some());
    let created = shell.sessions.peek().iter().find(|session| session.name == "created-in-dialog").cloned().unwrap();
    assert_eq!(created.home_dir, "~/workspace");
    assert_eq!(created.port, Some(22));
    assert_eq!(*shell.tabs.peek(), before_tabs);

    let form = click_button(dom, &list, "编辑 created-in-dialog");
    assert!(attribute(&form, "value", "created-in-dialog").is_some());
    fill_field(dom, &form, t("sessions.name"), "edited-in-dialog");
    submit_form(dom, &form);
    list = until(dom, |edits| attribute(edits, "aria-label", "浏览文件 edited-in-dialog").is_some());
    assert_eq!(shell.sessions.peek().iter().filter(|session| session.id == created.id).count(), 1);
    assert!(shell.sessions.peek().iter().any(|session| session.id == created.id && session.name == "edited-in-dialog"));

    // Returning from a new page discards its draft and leaves the same dialog open.
    let form = click_button(dom, &list, t("sessions.new"));
    fill_field(dom, &form, t("sessions.name"), "unsaved-draft");
    let returned = click_button(dom, &form, t("sessions.back"));
    assert!(*shell.session_manager.peek());
    assert!(attribute(&returned, "aria-label", t("sessions.new")).is_some());
    assert!(!shell.sessions.peek().iter().any(|session| session.name == "unsaved-draft"));
    assert_eq!(*shell.tabs.peek(), before_tabs);

    // A failed save stays on the editor, then permits another save.
    let form = click_button(dom, &returned, t("sessions.new"));
    fill_field(dom, &form, t("sessions.name"), "retry-save");
    submit_form(dom, &form);
    until(dom, |_| shell.toast.peek().as_ref().is_some_and(|text| text == "host is required"));
    assert!(*shell.session_manager.peek());
    fill_field(dom, &form, t("sessions.host"), "127.0.0.1");
    fill_field(dom, &form, t("sessions.username"), "tester");
    submit_form(dom, &form);
    until(dom, |edits| attribute(edits, "aria-label", "浏览文件 retry-save").is_some());

    // Existing ordering and deletion are available from the same list.
    click_element(dom, down);
    until(dom, |_| shell.sessions.peek().get(1).is_some_and(|session| session.id == ftp_id));
    click_element(dom, delete);
    until(dom, |_| shell.sessions.peek().iter().all(|session| session.id != ftp_id));

    click_element(dom, local);
    assert!(!*shell.session_manager.peek());
    let files = shell.tabs.peek().last().cloned().unwrap();
    assert_eq!(files.kind, TAB_BROWSER);
    assert_eq!(files.pane, pane);
    assert_eq!(files.session_id.as_deref(), Some(LOCAL_SESSION_ID));

    let list = click_button(dom, initial, t("menu.sessions"));
    let count = shell.tabs.peek().len();
    click_button(dom, &list, "打开终端 dialog-ssh");
    assert!(!*shell.session_manager.peek());
    let tabs = shell.tabs.peek();
    assert_eq!(tabs.len(), count + 1, "opening a shell must not add a file browser first");
    let terminal = tabs.last().unwrap();
    assert_eq!(terminal.kind, TAB_TERMINAL);
    assert_eq!(terminal.pane, pane);
    assert_eq!(terminal.session_id.as_deref(), Some(ssh_id.as_str()));
    assert_eq!(terminal.path.as_deref(), Some("~/deploy"));
    assert!(shell.terminals.peek().contains_key(&terminal.id));
    drop(tabs);

    // Escape returns from the editor first, then closes the list.
    let list = click_button(dom, initial, t("menu.sessions"));
    let overlay = list.iter().find_map(|edit| match edit {
        Mutation::NewEventListener { name, id } if name == "keydown" => Some(*id),
        _ => None,
    }).unwrap();
    click_button(dom, &list, t("sessions.new"));
    let escape = || Event::new(
        Rc::new(PlatformEventData::new(Box::new(SerializedKeyboardData::new(
            Key::Escape, Code::Escape, Location::Standard, false, Modifiers::empty(), false,
        )))) as Rc<dyn Any>,
        true,
    );
    dom.runtime().handle_event("keydown", escape(), overlay);
    assert!(attribute(&render(dom), "aria-label", t("sessions.new")).is_some());
    assert!(*shell.session_manager.peek());
    dom.runtime().handle_event("keydown", escape(), overlay);
    render(dom);
    assert!(!*shell.session_manager.peek());

    assert_terminal_host_key_decisions(dom, shell);
    assert_monitor_flow(dom, shell, &ssh_id);
    assert_tab_menu_flow(dom, shell, &ssh_id);
}

fn assert_tab_menu_flow(dom: &mut VirtualDom, mut shell: Shell, ssh_id: &str) {
    use super::super::history::NavHistory;
    use super::super::listing::{ListingView, SortKey, SortOrder};

    let path = shell.tabs.peek().iter()
        .find(|tab| tab.kind == TAB_BROWSER && tab.session_id.as_deref() == Some(LOCAL_SESSION_ID))
        .and_then(|tab| tab.path.clone()).unwrap();
    let window = shell.window_id.peek().clone();
    let mut background = tab(&window, "menu-background", TAB_BROWSER, &path, true);
    background.pane = "1".into();
    let mut terminal = tab(&window, "menu-terminal", TAB_TERMINAL, "/srv/menu files", false);
    terminal.session_id = Some(ssh_id.into());
    terminal.pane = "1".into();
    let (original, backend) = dioxus_terminal::TerminalLink::pair(24, 80);
    backend.feed(b"original terminal screen");
    let view = ListingView {
        sort: SortOrder { key: SortKey::Modified, ascending: false },
        widths: [Some(260.0), None, None],
    };
    let mut history = NavHistory::default();
    history.leave("/previous");
    // The preceding monitor test intentionally removed this session from the
    // UI list. Restore the saved sessions before testing new SSH shells.
    let sessions = runtime().block_on(core().sessions()).unwrap();
    dom.in_scope(ScopeId::APP, || {
        shell.sessions.set(sessions);
        shell.tabs.set(vec![
            tab(&window, "menu-files", TAB_BROWSER, &path, false), background, terminal,
            tab(&window, "menu-settings", TAB_SETTINGS, &path, true),
        ]);
        shell.focus.set("1".into());
        shell.views.write().insert("menu-files".into(), view);
        shell.nav.write().insert("menu-files".into(), history.clone());
        shell.terminals.write().clear();
        shell.terminals.write().insert("menu-terminal".into(), original.clone());
    });
    let loaded = render(dom);
    let files = attribute(&loaded, "data-xsftp-tab", "menu-files").unwrap();
    let terminal = attribute(&loaded, "data-xsftp-tab", "menu-terminal").unwrap();
    let settings = attribute(&loaded, "data-xsftp-tab", "menu-settings").unwrap();
    let open_menu = |dom: &mut VirtualDom, target| {
        let event = Event::new(
            Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>, true,
        );
        dom.runtime().handle_event("contextmenu", event, target);
        render(dom)
    };

    // A background tab is the action target, even when another pane was focused.
    let menu = open_menu(dom, files);
    assert_eq!(shell.focus.peek().as_str(), "0");
    assert!(shell.tabs.peek().iter().any(|tab| tab.id == "menu-files" && tab.active));
    assert!(shell.tabs.peek().iter().any(|tab| tab.id == "menu-background" && tab.active));
    assert!(attribute(&menu, "data-tab-action", "open-files").is_some());
    assert!(attribute(&menu, "data-tab-action", "split").is_some());
    for action in ["copy-ip", "monitor"] {
        let item = attribute(&menu, "data-tab-action", action).unwrap();
        assert!(is_disabled(&menu, item), "{action} must be unavailable for a local tab");
    }
    let duplicate = attribute(&menu, "data-tab-action", "duplicate").unwrap();
    click_element(dom, duplicate);
    assert!(shell.tab_menu.peek().is_none());
    let copy = shell.tabs.peek()[1].clone();
    assert_ne!(copy.id, "menu-files");
    assert_eq!(copy.kind, TAB_BROWSER);
    assert_eq!(copy.pane, "0");
    assert_eq!(copy.path.as_deref(), Some(path.as_str()));
    assert_eq!(copy.session_id.as_deref(), Some(LOCAL_SESSION_ID));
    assert!(copy.active);
    assert_eq!(shell.views.peek().get(&copy.id), Some(&view));
    assert_eq!(shell.nav.peek().get(&copy.id), Some(&history));
    dom.in_scope(ScopeId::APP, || {
        shell.views.write().insert(copy.id.clone(), ListingView::default());
        shell.nav.write().get_mut(&copy.id).unwrap().back();
        close_tab(shell, &copy.id);
    });
    render(dom);
    assert_eq!(shell.views.peek().get("menu-files"), Some(&view));
    assert_eq!(shell.nav.peek().get("menu-files"), Some(&history));

    let menu = open_menu(dom, files);
    let open = attribute(&menu, "data-tab-action", "open-files").unwrap();
    click_element(dom, open);
    let browser = shell.tabs.peek()[1].clone();
    assert_eq!(browser.kind, TAB_BROWSER);
    assert_eq!(browser.path.as_deref(), Some(path.as_str()));
    assert_eq!(browser.pane, "0");
    dom.in_scope(ScopeId::APP, || close_tab(shell, &browser.id));
    render(dom);

    // Duplicating a terminal creates a fresh link in the source pane, immediately
    // after the source. Its screen and lifetime are independent of the original.
    let count = shell.tabs.peek().len();
    if std::env::var_os("XSFTP_TEST_CLIPBOARD").is_some() {
        // Run only under an isolated Xvfb clipboard. The configured address is
        // copied literally, without the port or a DNS lookup.
        let saved_host = shell.sessions.peek().iter().find(|session| session.id == ssh_id).unwrap().host.clone();
        for host in ["127.0.0.1", "2001:db8::9", "ssh.example.test"] {
            dom.in_scope(ScopeId::APP, || {
                shell.sessions.write().iter_mut().find(|session| session.id == ssh_id).unwrap().host = Some(host.into());
            });
            let menu = open_menu(dom, terminal);
            let copy_ip = attribute(&menu, "data-tab-action", "copy-ip").unwrap();
            assert!(!is_disabled(&menu, copy_ip));
            click_element(dom, copy_ip);
            let text = runtime().block_on(crate::platform::clipboard::receive(crate::platform::clipboard::read_text())).unwrap();
            assert_eq!(text, host);
            assert!(shell.tab_menu.peek().is_none());
        }
        dom.in_scope(ScopeId::APP, || {
            shell.sessions.write().iter_mut().find(|session| session.id == ssh_id).unwrap().host = saved_host;
        });
    }
    let menu = open_menu(dom, terminal);
    let monitor = attribute(&menu, "data-tab-action", "monitor").unwrap();
    assert!(!is_disabled(&menu, monitor));
    let monitored = click_element(dom, monitor);
    assert_eq!(*shell.monitors.peek(), vec![ssh_id]);
    assert_eq!(shell.tabs.peek().len(), count);
    assert_eq!(shell.terminals.peek().get("menu-terminal"), Some(&original));
    let menu = open_menu(dom, terminal);
    click_element(dom, attribute(&menu, "data-tab-action", "monitor").unwrap());
    assert_eq!(shell.monitors.peek().len(), 1, "the same session reuses its monitor");
    click_button(dom, &monitored, t("monitor.close"));
    assert!(shell.monitors.peek().is_empty());

    let menu = open_menu(dom, terminal);
    assert_eq!(shell.tab_menu.peek().as_ref().unwrap().tab_id, "menu-terminal");
    let duplicate = attribute(&menu, "data-tab-action", "duplicate").unwrap();
    click_element(dom, duplicate);
    let tabs = shell.tabs.peek();
    let index = tabs.iter().position(|tab| tab.id == "menu-terminal").unwrap();
    let copy = tabs[index + 1].clone();
    drop(tabs);
    assert_eq!(copy.kind, TAB_TERMINAL);
    assert_eq!(copy.pane, "1");
    assert_eq!(shell.focus.peek().as_str(), "1");
    assert_eq!(copy.session_id.as_deref(), Some(ssh_id));
    assert_eq!(copy.path.as_deref(), Some("/srv/menu files"));
    assert_ne!(shell.terminals.peek().get(&copy.id).unwrap(), &original);
    assert!(!shell.terminals.peek().get(&copy.id).unwrap().all_text().contains("original terminal screen"));
    dom.in_scope(ScopeId::APP, || close_tab(shell, &copy.id));
    render(dom);
    assert_eq!(shell.terminals.peek().get("menu-terminal"), Some(&original));
    assert!(original.all_text().contains("original terminal screen"));

    let menu = open_menu(dom, terminal);
    let opened = click_element(dom, attribute(&menu, "data-tab-action", "open-files").unwrap());
    let tabs = shell.tabs.peek();
    let index = tabs.iter().position(|tab| tab.id == "menu-terminal").unwrap();
    let browser = &tabs[index + 1];
    assert_eq!(browser.kind, TAB_BROWSER);
    assert_eq!(browser.pane, "1");
    assert_eq!(browser.path.as_deref(), Some("/srv/menu files"));
    assert_eq!(browser.session_id.as_deref(), Some(ssh_id));
    let browser_id = browser.id.clone();
    drop(tabs);
    assert_eq!(shell.terminals.peek().get("menu-terminal"), Some(&original));
    let remote_files = attribute(&opened, "data-xsftp-tab", &browser_id).unwrap();
    let menu = open_menu(dom, remote_files);
    let monitor = attribute(&menu, "data-tab-action", "monitor").unwrap();
    assert!(!is_disabled(&menu, monitor));
    let monitored = click_element(dom, monitor);
    assert_eq!(*shell.monitors.peek(), vec![ssh_id]);
    click_button(dom, &monitored, t("monitor.close"));
    dom.in_scope(ScopeId::APP, || {
        shell.sessions.write().iter_mut().find(|session| session.id == ssh_id).unwrap().protocol = xsftp_core::PROTOCOL_FTP.into();
    });
    let menu = open_menu(dom, remote_files);
    assert!(!is_disabled(&menu, attribute(&menu, "data-tab-action", "copy-ip").unwrap()));
    assert!(is_disabled(&menu, attribute(&menu, "data-tab-action", "monitor").unwrap()));
    dom.in_scope(ScopeId::APP, || {
        shell.sessions.write().iter_mut().find(|session| session.id == ssh_id).unwrap().protocol = xsftp_core::PROTOCOL_SFTP.into();
        shell.tab_menu.set(None);
    });
    render(dom);

    // Dismissing a menu never creates a tab; settings do not get this menu.
    let count = shell.tabs.peek().len();
    let menu = open_menu(dom, files);
    let backdrop = menu.iter().find_map(|edit| match edit {
        Mutation::NewEventListener { name, id } if name == "mousedown" => Some(*id),
        _ => None,
    }).expect("tab menu backdrop");
    let event = Event::new(
        Rc::new(PlatformEventData::new(Box::<SerializedMouseData>::default())) as Rc<dyn Any>, true,
    );
    dom.runtime().handle_event("mousedown", event, backdrop);
    render(dom);
    assert!(shell.tab_menu.peek().is_none());
    let menu = open_menu(dom, files);
    let root = attribute(&menu, "aria-label", t("tab.menu")).unwrap();
    let event = Event::new(
        Rc::new(PlatformEventData::new(Box::new(SerializedKeyboardData::new(
            Key::Escape, Code::Escape, Location::Standard, false, Modifiers::empty(), false,
        )))) as Rc<dyn Any>, true,
    );
    dom.runtime().handle_event("keydown", event, root);
    render(dom);
    assert!(shell.tab_menu.peek().is_none());
    assert_eq!(shell.tabs.peek().len(), count);
    open_menu(dom, settings);
    assert!(shell.tab_menu.peek().is_none());

    // Splitting a background tab moves that tab, keeps its source pane usable,
    // and inserts the new pane before the panes already on its right.
    let mut right = tab(&window, "split-right", TAB_BROWSER, &path, true);
    right.pane = "1".into();
    let mut terminal_tab = tab(&window, "split-terminal", TAB_TERMINAL, "/srv/menu files", true);
    terminal_tab.pane = "2".into();
    terminal_tab.session_id = Some(ssh_id.into());
    dom.in_scope(ScopeId::APP, || {
        shell.tabs.set(vec![
            tab(&window, "split-source", TAB_BROWSER, &path, false),
            tab(&window, "split-stay", TAB_BROWSER, &path, true), right, terminal_tab,
        ]);
        shell.focus.set("1".into());
        shell.terminals.write().clear();
        shell.terminals.write().insert("split-terminal".into(), original.clone());
    });
    let loaded = render(dom);
    let source = attribute(&loaded, "data-xsftp-tab", "split-source").unwrap();
    let menu = open_menu(dom, source);
    let moved = click_element(dom, attribute(&menu, "data-tab-action", "split").unwrap());
    let tabs = shell.tabs.peek();
    assert_eq!(tabs.len(), 4);
    for (id, pane) in [("split-stay", "0"), ("split-source", "1"), ("split-right", "2"), ("split-terminal", "3")] {
        assert!(tabs.iter().any(|tab| tab.id == id && tab.pane == pane && tab.active));
    }
    drop(tabs);
    assert_eq!(shell.focus.peek().as_str(), "1");
    assert!(shell.tab_menu.peek().is_none());
    assert_eq!(shell.terminals.peek().get("split-terminal"), Some(&original));

    // A sole file tab stays put; its copy opens in the new pane.
    let source = attribute(&moved, "data-xsftp-tab", "split-source").unwrap();
    let menu = open_menu(dom, source);
    let copied = click_element(dom, attribute(&menu, "data-tab-action", "split").unwrap());
    let tabs = shell.tabs.peek();
    assert_eq!(tabs.len(), 5);
    assert!(tabs.iter().any(|tab| tab.id == "split-source" && tab.pane == "1" && tab.active));
    let copy = tabs.iter().find(|tab| tab.pane == "2").unwrap();
    assert_ne!(copy.id, "split-source");
    assert_eq!(copy.kind, TAB_BROWSER);
    assert_eq!(copy.path.as_deref(), Some(path.as_str()));
    assert!(copy.active);
    drop(tabs);
    assert_eq!(shell.focus.peek().as_str(), "2");

    // A sole terminal also splits, with a fresh shell rather than a shared link.
    let terminal = attribute(&copied, "data-xsftp-tab", "split-terminal").unwrap();
    let menu = open_menu(dom, terminal);
    click_element(dom, attribute(&menu, "data-tab-action", "split").unwrap());
    let tabs = shell.tabs.peek();
    assert_eq!(tabs.len(), 6);
    assert!(tabs.iter().any(|tab| tab.id == "split-terminal" && tab.pane == "4" && tab.active));
    let copy = tabs.iter().find(|tab| tab.pane == "5").unwrap();
    assert_eq!(copy.kind, TAB_TERMINAL);
    assert_eq!(copy.session_id.as_deref(), Some(ssh_id));
    assert_eq!(copy.path.as_deref(), Some("/srv/menu files"));
    assert!(copy.active);
    assert_ne!(shell.terminals.peek().get(&copy.id).unwrap(), &original);
    assert_eq!(shell.terminals.peek().get("split-terminal"), Some(&original));
    assert!(original.all_text().contains("original terminal screen"));
    drop(tabs);
    assert_eq!(shell.focus.peek().as_str(), "5");
}

fn assert_monitor_flow(dom: &mut VirtualDom, mut shell: Shell, session_id: &str) {
    let mut remote = tab(&shell.window_id.peek(), "monitor-browser", TAB_BROWSER, "/", true);
    remote.session_id = Some(session_id.into());
    dom.in_scope(ScopeId::APP, || shell.tabs.with_mut(|tabs| {
        for tab in tabs.iter_mut().filter(|tab| tab.pane == "0") { tab.active = false; }
        tabs.push(remote);
    }));
    let browser = render(dom);
    let trigger = attribute(&browser, "aria-label", t("monitor.open")).expect("SFTP toolbar monitor button");
    let tabs = shell.tabs.peek().clone();
    let opened = click_element(dom, trigger);
    let window = attribute(&opened, "data-monitor-session", session_id).expect("non-modal monitor");
    assert_eq!(*shell.monitors.peek(), vec![session_id]);
    assert_eq!(*shell.tabs.peek(), tabs, "monitoring must not replace the file/terminal tab");
    assert!(attribute(&opened, "aria-modal", "true").is_none(), "monitor must not install a modal overlay");
    let close = attribute(&opened, "aria-label", t("monitor.close")).unwrap();
    let collapse = attribute(&opened, "aria-label", t("monitor.collapse")).unwrap();
    click_button(dom, &opened, "每 5 秒刷新");
    let folded = click_element(dom, collapse);
    assert_eq!(attribute(&folded, "aria-label", t("monitor.expand")), Some(collapse));
    click_element(dom, collapse);
    let again = click_element(dom, trigger);
    assert_eq!(shell.monitors.peek().len(), 1, "reopening a session brings its existing monitor forward");
    assert!(attribute(&again, "data-monitor-session", session_id).is_none());
    let terminal = shell.tabs.peek().iter().find(|tab| tab.kind == TAB_TERMINAL).unwrap().id.clone();
    let switched = activate(dom, shell, &terminal);
    assert!(switched.iter().all(|edit| !matches!(edit, Mutation::Remove { id } if *id == window)));
    assert_eq!(*shell.monitors.peek(), vec![session_id]);
    click_element(dom, close);
    assert!(shell.monitors.peek().is_empty());

    dom.in_scope(ScopeId::APP, || {
        super::super::monitor::open_monitor(shell, LOCAL_SESSION_ID);
        assert!(shell.monitors.peek().is_empty(), "local/FTP sessions do not offer server monitoring");
        super::super::monitor::open_monitor(shell, session_id);
    });
    render(dom);
    dom.in_scope(ScopeId::APP, || shell.sessions.write().retain(|session| session.id != session_id));
    until(dom, |_| shell.monitors.peek().is_empty());
}

fn assert_terminal_host_key_decisions(dom: &mut VirtualDom, mut shell: Shell) {
    let terminal_info = xsftp_core::HostKeyInfo {
        host: "terminal.test".into(), port: 22, key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:terminal-test".into(), public_key: "terminal-test".into(),
    };
    let (reply, answer) = tokio::sync::oneshot::channel();
    let browser_info = xsftp_core::HostKeyInfo { host: "browser.test".into(), ..terminal_info.clone() };
    dom.in_scope(ScopeId::APP, || {
        shell.terminal_host_key.set(Some(super::super::state::TerminalHostKey { info: terminal_info.clone(), reply }));
        shell.host_key.set(Some(browser_info));
    });
    let prompt = render(dom);
    click_button(dom, &prompt, t("dialog.reject"));
    assert!(shell.host_key.peek().is_none());
    assert!(shell.terminal_host_key.peek().is_some(), "the browser's decision must not answer the terminal's prompt");
    click_button(dom, &prompt, t("dialog.trust"));
    until(dom, |_| shell.terminal_host_key.peek().is_none());
    assert!(runtime().block_on(answer).unwrap());

    let (reply, answer) = tokio::sync::oneshot::channel();
    dom.in_scope(ScopeId::APP, || {
        shell.terminal_host_key.set(Some(super::super::state::TerminalHostKey { info: terminal_info, reply }));
    });
    let prompt = render(dom);
    click_button(dom, &prompt, t("dialog.reject"));
    assert!(!runtime().block_on(answer).unwrap());
    assert!(shell.terminal_host_key.peek().is_none());
}

fn assert_pane_focus_follows_mouse(
    dom: &mut VirtualDom,
    mut shell: Shell,
    paths: [&str; 3],
    files: [&str; 3],
) {
    let window_id = shell.window_id.peek().clone();
    let ids = ["focus-left", "focus-middle", "focus-right"];
    let tabs = ids
        .iter()
        .enumerate()
        .map(|(index, id)| {
            let mut tab = tab(&window_id, id, TAB_BROWSER, paths[index], true);
            tab.pane = index.to_string();
            tab
        })
        .collect();
    dom.in_scope(ScopeId::APP, || {
        shell.tabs.set(tabs);
        shell.focus.set("1".into());
    });
    let loaded = until(dom, |edits| {
        files
            .iter()
            .all(|file| attribute(edits, "data-xsftp-row", file).is_some())
    });

    for index in 0..3 {
        let pane = index.to_string();
        let row = attribute(&loaded, "data-xsftp-row", files[index]).unwrap();
        let targets = [
            row,
            attribute(&loaded, "data-xsftp-files", ids[index]).unwrap(),
            attribute(&loaded, "value", paths[index]).unwrap(),
            attribute(&loaded, "data-xsftp-tab", ids[index]).unwrap(),
        ];
        for target in targets {
            for button in [MouseButton::Primary, MouseButton::Secondary] {
                let previous = ((index + 1) % 3).to_string();
                dom.in_scope(ScopeId::APP, || shell.focus.set(previous.clone()));
                render(dom);
                let data = SerializedMouseData::new(
                    Some(button),
                    Default::default(),
                    Coordinates::new(
                        Default::default(),
                        Default::default(),
                        Default::default(),
                        Default::default(),
                    ),
                    Default::default(),
                );
                let event = Event::new(
                    Rc::new(PlatformEventData::new(Box::new(data))) as Rc<dyn Any>,
                    true,
                );
                dom.runtime().handle_event("mousedown", event, target);
                assert_eq!(
                    shell.focus.peek().as_str(),
                    pane,
                    "{button:?} must focus the pane on press"
                );
                let edits = render(dom);
                assert!(
                    attribute(&edits, "class", "pane focused").is_some(),
                    "the title highlight must follow the focused pane"
                );
                assert_browser_retained(&edits, row);
            }
        }
    }
    // Collapsing changes only layout: the same file browsers, selection and
    // normal width ratios must still be present after expansion.
    dom.in_scope(ScopeId::APP, || shell.pane_widths.set(vec![200.0, 350.0, 450.0]));
    render(dom);
    let toggle = attribute(&loaded, "data-xsftp-pane-toggle", "1").unwrap();
    let middle_row = attribute(&loaded, "data-xsftp-row", files[1]).unwrap();
    for _ in 0..3 {
        let folded = click_element(dom, toggle);
        assert!(shell.pane_collapsed.peek().contains(&1));
        assert_eq!(attribute(&folded, "aria-label", "展开分栏 2"), Some(toggle));
        assert!(attribute(&folded, "style", "flex: 0 0 36px; min-width: 36px;").is_some());
        assert_browser_retained(&folded, middle_row);
        let expanded = click_element(dom, toggle);
        assert!(shell.pane_collapsed.peek().is_empty());
        assert_eq!(attribute(&expanded, "aria-label", "折叠分栏 2"), Some(toggle));
        assert!(attribute(&expanded, "style", "flex: 350.000 1 0px; min-width: 0px;").is_some());
        assert_browser_retained(&expanded, middle_row);
        assert_eq!(*shell.pane_widths.peek(), vec![200.0, 350.0, 450.0]);
    }
    dom.in_scope(ScopeId::APP, || shell.pane_widths.set(Vec::new()));
    render(dom);
    click_element(dom, toggle);
    let expanded = click_element(dom, toggle);
    assert!(attribute(&expanded, "style", "flex: 1 1 0px; min-width: 0px;").is_some());
}
