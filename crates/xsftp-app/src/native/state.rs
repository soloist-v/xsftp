use crate::i18n::{tf, tr};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use xsftp_core::{
    normalize_pane, pane_index, Core, Error, HostKeyInfo, Result, Session, Settings, TabModel,
    TaskView, Theme, LOCAL_SESSION_ID, TAB_BROWSER, TAB_SETTINGS, TAB_TERMINAL,
};
use zgui::prelude::*;
use zgui::reactive::ArcRwSignal;
use zgui_ui::toast::{use_toaster, Toast, ToastKind, ToastQueue};

use super::{
    browser::BrowserState, dialogs::FileDialog, editor::EditRequest, terminal::TerminalSession,
};

#[derive(Clone, Copy)]
pub struct AppState {
    pub core: StoredValue<Arc<Core>, LocalStorage>,
    pub sessions: RwSignal<Vec<Session>, LocalStorage>,
    pub settings: RwSignal<Settings, LocalStorage>,
    pub themes: RwSignal<Vec<Theme>, LocalStorage>,
    pub editors: StoredValue<BTreeMap<EditRequest, WindowHandle>, LocalStorage>,
    open_windows: StoredValue<BTreeSet<String>, LocalStorage>,
    exiting: StoredValue<bool, LocalStorage>,
}

impl AppState {
    pub fn new(
        core: Arc<Core>,
        sessions: Vec<Session>,
        settings: Settings,
        themes: Vec<Theme>,
    ) -> Self {
        Self {
            core: StoredValue::new_local(core),
            sessions: RwSignal::new_local(sessions),
            settings: RwSignal::new_local(settings),
            themes: RwSignal::new_local(themes),
            editors: StoredValue::new_local(BTreeMap::new()),
            open_windows: StoredValue::new_local(BTreeSet::new()),
            exiting: StoredValue::new_local(false),
        }
    }

    pub fn current() -> Self {
        use_local_context::<Self>().expect("application context")
    }

    pub fn session(self, id: &str) -> Option<Session> {
        self.sessions
            .with_untracked(|sessions| sessions.iter().find(|session| session.id == id).cloned())
    }

    pub fn mark_exiting(self) {
        self.exiting.set_value(true);
    }

    pub fn track_window(self, id: &str) {
        self.open_windows.update_value(|open| {
            open.insert(id.to_owned());
        });
    }

    /// Removes `id` from tracked open windows and returns `true` when the closed
    /// window should be deleted from storage (i.e. other windows remain open and
    /// the application itself is not exiting).
    pub fn untrack_window(self, id: &str) -> bool {
        let exiting = self.exiting.get_value();
        self.open_windows
            .try_update_value(|open| should_delete_closed_window(open, id, exiting))
            .unwrap_or(false)
    }
}

fn should_delete_closed_window(
    open_windows: &mut BTreeSet<String>,
    id: &str,
    exiting: bool,
) -> bool {
    open_windows.remove(id) && !exiting && !open_windows.is_empty()
}

#[derive(Clone)]
pub struct Tab {
    pub id: String,
    pub kind: String,
    pub pane: u32,
    pub session: String,
    pub path: ArcRwSignal<String>,
    pub browser: Option<BrowserState>,
    pub terminal: Option<Arc<TerminalSession>>,
}

impl Tab {
    fn restore(model: TabModel) -> Self {
        let path = model.path.unwrap_or_else(|| "~".into());
        let browser = (model.kind == TAB_BROWSER).then(|| BrowserState::new(&path));
        Self {
            id: model.id,
            kind: model.kind,
            pane: pane_index(&model.pane),
            session: model.session_id.unwrap_or_else(|| LOCAL_SESSION_ID.into()),
            path: ArcRwSignal::new(path),
            browser,
            terminal: None,
        }
    }

    fn new(kind: &str, pane: u32, session: &str, path: String) -> Self {
        let browser = (kind == TAB_BROWSER).then(|| BrowserState::new(&path));
        Self {
            id: next_id(),
            kind: kind.into(),
            pane,
            session: session.into(),
            path: ArcRwSignal::new(path),
            browser,
            terminal: None,
        }
    }

    pub fn title(&self, app: AppState) -> String {
        let name = app.sessions.with(|sessions| {
            sessions
                .iter()
                .find(|session| session.id == self.session)
                .map(|session| crate::i18n::session_name(session).to_owned())
                .unwrap_or_else(|| { tr("Local") }.into())
        });
        if self.kind == TAB_TERMINAL {
            tf("Terminal · {name}", &[("name", name)])
        } else {
            name
        }
    }

    pub fn display_title(&self, workbench: Workbench) -> String {
        let base = self.title(workbench.app);
        if self.kind != TAB_BROWSER {
            return base;
        }
        let duplicates = workbench.tabs.with(|tabs| {
            tabs.iter()
                .filter(|other| other.kind == TAB_BROWSER && other.session == self.session)
                .count()
                > 1
        });
        if !duplicates {
            return base;
        }
        let protocol = workbench
            .app
            .session(&self.session)
            .map(|session| session.protocol)
            .unwrap_or_else(|| xsftp_core::PROTOCOL_LOCAL.into());
        let path = self.path.get();
        let leaf = xsftp_core::paths::file_name(&protocol, &path);
        if leaf.is_empty() || leaf == "~" {
            base
        } else {
            format!("{base} · {leaf}")
        }
    }

    pub fn tooltip(&self, app: AppState) -> String {
        let session = app.session(&self.session);
        let name = session
            .as_ref()
            .map(|session| crate::i18n::session_name(session).to_owned())
            .unwrap_or_else(|| { tr("Local") }.into());
        let endpoint = session
            .as_ref()
            .filter(|session| !session.is_local())
            .map(|session| session.endpoint());
        let path = self.path.get();
        if self.kind == TAB_TERMINAL {
            match endpoint {
                Some(endpoint) => tf(
                    "Terminal · {name} ({endpoint})",
                    &[("name", name), ("endpoint", endpoint)],
                ),
                None => tf("Terminal · {name}", &[("name", name)]),
            }
        } else {
            match endpoint {
                Some(endpoint) => format!("{name} ({endpoint}) · {path}"),
                None => format!("{name} · {path}"),
            }
        }
    }
}

pub struct HostQuestion {
    pub info: HostKeyInfo,
    pub answer: oneshot::Sender<bool>,
}

pub type HostRequests = mpsc::UnboundedSender<HostQuestion>;

pub async fn verify_host<T, F>(
    core: &Core,
    requests: &HostRequests,
    mut call: impl FnMut() -> F,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let mut retry_known = true;
    loop {
        let info = match call().await {
            Err(Error::HostKeyUntrusted(info)) => info,
            result => return result,
        };
        // Another operation may have received approval while this one was connecting.
        if retry_known
            && core
                .db
                .known_host(&info.host, info.port)
                .await?
                .is_some_and(|known| known.fingerprint == info.fingerprint)
        {
            retry_known = false;
            continue;
        }
        let (answer, reply) = oneshot::channel();
        requests
            .send(HostQuestion {
                info: info.clone(),
                answer,
            })
            .map_err(|_| Error::Cancelled)?;
        if !reply.await.unwrap_or(false) {
            return Err(Error::Cancelled);
        }
        retry_known = false;
    }
}

#[derive(Clone, Copy)]
pub struct Workbench {
    pub app: AppState,
    pub id: StoredValue<String, LocalStorage>,
    pub tabs: RwSignal<Vec<Tab>, LocalStorage>,
    pub active: RwSignal<BTreeMap<u32, String>, LocalStorage>,
    pub focused: RwSignal<u32>,
    pub collapsed: RwSignal<BTreeSet<u32>, LocalStorage>,
    pub session_dialog: RwSignal<bool, LocalStorage>,
    pub command: RwSignal<Option<FileDialog>, LocalStorage>,
    pub monitors: RwSignal<Vec<Session>, LocalStorage>,
    pub front_monitor: RwSignal<Option<String>, LocalStorage>,
    pub tasks: RwSignal<Arc<[TaskView]>, LocalStorage>,
    pub prompt: RwSignal<Option<xsftp_core::Prompt>, LocalStorage>,
    pub revision: RwSignal<u64>,
    pub host_questions: RwSignal<VecDeque<HostQuestion>, LocalStorage>,
    pub hosts: StoredValue<HostRequests, LocalStorage>,
    pub transfers_expanded: RwSignal<bool, LocalStorage>,
    toasts: ToastQueue,
    owner: UnsyncCallback<Box<dyn Future<Output = ()>>>,
    saved: StoredValue<mpsc::UnboundedSender<Vec<TabModel>>, LocalStorage>,
}

impl Workbench {
    pub fn new(id: String, mut models: Vec<TabModel>) -> Self {
        let app = AppState::current();
        let core = super::shared_core(app);
        let home = app
            .session(LOCAL_SESSION_ID)
            .map_or_else(|| "~".into(), |local| local.home_dir);
        super::layout::migrate_session_tabs(&mut models, &home);
        let had_settings_tab = models.iter().any(|model| model.kind == TAB_SETTINGS);
        models.retain(|model| {
            model.kind == TAB_BROWSER
                && model
                    .session_id
                    .as_deref()
                    .is_none_or(|id| app.session(id).is_some())
        });
        let mut active = BTreeMap::new();
        for model in &models {
            let pane = pane_index(&model.pane);
            if model.active || !active.contains_key(&pane) {
                active.insert(pane, model.id.clone());
            }
        }
        let mut tabs: Vec<_> = models.into_iter().map(Tab::restore).collect();
        if tabs.is_empty() {
            let local = Tab::new(TAB_BROWSER, 0, LOCAL_SESSION_ID, home);
            active.insert(0, local.id.clone());
            tabs.push(local);
        }
        let focused = active.keys().next().copied().unwrap_or(0);

        let (saved, mut saves) = mpsc::unbounded_channel::<Vec<TabModel>>();
        let persistence_core = core.clone();
        let window_id = id.clone();
        crate::runtime::runtime().spawn(async move {
            while let Some(mut tabs) = saves.recv().await {
                while let Ok(newer) = saves.try_recv() {
                    tabs = newer;
                }
                if let Err(error) = persistence_core.save_tabs(&window_id, &tabs).await {
                    tracing::warn!(%error, "could not save workspace tabs");
                }
            }
        });

        let (hosts, mut host_requests) = mpsc::unbounded_channel::<HostQuestion>();
        let host_questions = RwSignal::new_local(VecDeque::<HostQuestion>::new());
        spawn_local(async move {
            while let Some(question) = host_requests.recv().await {
                if !question.answer.is_closed() {
                    host_questions.update(|pending| pending.push_back(question));
                }
            }
        });

        let owner = Owner::current().expect("window owner").downgrade();
        let spawn = UnsyncCallback::new(move |action: Box<dyn Future<Output = ()>>| {
            if let Some(owner) = owner.upgrade() {
                owner.with(|| {
                    spawn_local(Box::into_pin(action));
                });
            }
        });

        let state = Self {
            app,
            id: StoredValue::new_local(id),
            tabs: RwSignal::new_local(tabs),
            active: RwSignal::new_local(active),
            focused: RwSignal::new(focused),
            collapsed: RwSignal::new_local(BTreeSet::new()),
            session_dialog: RwSignal::new_local(false),
            command: RwSignal::new_local(None),
            monitors: RwSignal::new_local(Vec::new()),
            front_monitor: RwSignal::new_local(None),
            tasks: RwSignal::new_local(core.engine.subscribe().borrow().clone()),
            prompt: RwSignal::new_local(core.prompt()),
            revision: RwSignal::new(0),
            host_questions,
            hosts: StoredValue::new_local(hosts),
            transfers_expanded: RwSignal::new_local(true),
            toasts: use_toaster().expect("window toaster"),
            owner: spawn,
            saved: StoredValue::new_local(saved),
        };
        if had_settings_tab {
            state.persist();
        }
        state.follow_core();
        state
    }

    pub fn current() -> Self {
        use_local_context::<Self>().expect("workspace context")
    }

    pub fn core(self) -> Arc<Core> {
        self.app.core.get_value()
    }

    // Persistent actions start at the window's owner so a menu can close while an action runs.
    pub fn scope(self, action: impl Future<Output = ()> + 'static) {
        let _ = self.owner.try_run(Box::new(action));
    }

    pub fn run<T: Send + 'static>(
        self,
        work: impl Future<Output = Result<T>> + Send + 'static,
        done: impl FnOnce(T) + 'static,
    ) {
        self.scope(async move {
            match background(work).await {
                Ok(value) => done(value),
                Err(Error::Cancelled) => {}
                Err(error) => self.error(error.to_string()),
            }
        });
    }

    pub fn notice(self, message: impl Into<String>) {
        self.toasts
            .push(Toast::new(message).duration(Duration::from_secs(4)));
    }

    pub fn error(self, message: impl Into<String>) {
        let message = crate::i18n::message(&message.into());
        self.toasts.push(
            Toast::new(message)
                .kind(ToastKind::Error)
                .duration(Duration::from_secs(7)),
        );
    }

    pub fn reload(self) {
        self.revision
            .update(|revision| *revision = revision.wrapping_add(1));
    }

    pub fn panes(self) -> Vec<u32> {
        self.tabs.with(|tabs| {
            let panes: BTreeSet<_> = tabs.iter().map(|tab| tab.pane).collect();
            if panes.is_empty() {
                vec![0]
            } else {
                panes.into_iter().collect()
            }
        })
    }

    pub fn selected(self, pane: u32, id: &str) -> bool {
        self.active
            .with(|active| active.get(&pane).is_some_and(|selected| selected == id))
    }

    pub fn select(self, pane: u32, id: &str) {
        self.focused.set(pane);
        self.active.update(|active| {
            active.insert(pane, id.into());
        });
        self.persist();
    }

    pub fn open_browser(self, pane: u32, session: &Session, path: String) {
        self.add(Tab::new(TAB_BROWSER, pane, &session.id, path));
    }

    pub fn open_terminal(
        self,
        pane: u32,
        session: &Session,
        path: String,
        startup: Option<String>,
    ) {
        if !session.is_local() && session.protocol != xsftp_core::PROTOCOL_SFTP {
            self.error(tr("Terminals support local and SFTP (SSH) sessions only"));
            return;
        }
        let mut tab = Tab::new(TAB_TERMINAL, pane, &session.id, path.clone());
        tab.terminal = Some(super::terminal::start(
            self,
            session.id.clone(),
            path,
            startup,
        ));
        self.add(tab);
    }

    fn add(self, tab: Tab) {
        let (pane, id) = (tab.pane, tab.id.clone());
        self.collapsed.update(|collapsed| {
            collapsed.remove(&pane);
        });
        self.tabs.update(|tabs| tabs.push(tab));
        self.select(pane, &id);
    }

    pub fn close_tab(self, pane: u32, id: &str) {
        let remaining = self
            .tabs
            .try_update(|tabs| {
                tabs.retain(|tab| tab.id != id);
                tabs.iter()
                    .find(|tab| tab.pane == pane)
                    .or_else(|| tabs.first())
                    .cloned()
            })
            .flatten();
        self.active.update(|active| {
            if active.get(&pane).is_some_and(|current| current == id) {
                active.remove(&pane);
                if let Some(tab) = remaining.as_ref().filter(|tab| tab.pane == pane) {
                    active.insert(pane, tab.id.clone());
                }
            }
        });
        if let Some(tab) = remaining {
            if self.focused.get_untracked() == pane {
                self.focused.set(tab.pane);
            }
            self.persist();
        } else if let Some(local) = self.app.session(LOCAL_SESSION_ID) {
            self.open_browser(0, &local, local.home_dir.clone());
        }
    }

    pub fn remove_session_tabs(self, session: &str) {
        let ids = self.tabs.with_untracked(|tabs| {
            tabs.iter()
                .filter(|tab| tab.session == session)
                .map(|tab| (tab.pane, tab.id.clone()))
                .collect::<Vec<_>>()
        });
        for (pane, id) in ids {
            self.close_tab(pane, &id);
        }
        self.monitors
            .update(|list| list.retain(|item| item.id != session));
        if self
            .front_monitor
            .with_untracked(|front| front.as_deref() == Some(session))
        {
            let next = self
                .monitors
                .with_untracked(|list| list.last().map(|item| item.id.clone()));
            self.front_monitor.set(next);
        }
    }

    pub fn duplicate(self, tab: &Tab) {
        match self.app.session(&tab.session) {
            Some(session) if tab.kind == TAB_TERMINAL => {
                self.open_terminal(tab.pane, &session, tab.path.get_untracked(), None);
            }
            Some(session) if tab.kind == TAB_BROWSER => {
                self.open_browser(tab.pane, &session, tab.path.get_untracked());
            }
            _ => {}
        }
    }

    pub fn move_to_new_pane(self, id: &str) {
        let mut tabs = self.tabs.get_untracked();
        let mut active = self.active.get_untracked();
        let Some(moved) = move_tab_to_new_pane(&mut tabs, &mut active, id) else {
            return;
        };

        self.collapsed.update(|collapsed| {
            collapsed.remove(&moved.destination);
            if moved.source_empty {
                collapsed.remove(&moved.source);
            }
        });
        self.active.set(active);
        self.focused.set(moved.destination);
        self.tabs.set(tabs);
        self.persist();
    }

    pub fn move_tab_to(self, id: &str, destination: u32, before: Option<&str>) {
        let mut tabs = self.tabs.get_untracked();
        let mut active = self.active.get_untracked();
        let Some(moved) = move_tab_to(&mut tabs, &mut active, id, destination, before) else {
            return;
        };

        self.collapsed.update(|collapsed| {
            collapsed.remove(&moved.destination);
            if moved.source_empty {
                collapsed.remove(&moved.source);
            }
        });
        self.active.set(active);
        self.focused.set(moved.destination);
        self.tabs.set(tabs);
        self.persist();
    }

    pub fn split_pane(self, pane: u32) {
        let pane_tabs = self.tabs.with_untracked(|tabs| {
            tabs.iter()
                .filter(|tab| tab.pane == pane)
                .cloned()
                .collect::<Vec<_>>()
        });
        let active_id = self
            .active
            .with_untracked(|active| active.get(&pane).cloned());
        let selected = active_id
            .as_deref()
            .and_then(|id| pane_tabs.iter().find(|tab| tab.id == id))
            .or_else(|| pane_tabs.first())
            .cloned();
        let Some(selected) = selected else {
            return;
        };
        if pane_tabs.len() > 1 {
            self.move_to_new_pane(&selected.id);
            return;
        }
        let Some(session) = self.app.session(&selected.session) else {
            return;
        };
        let destination = self
            .tabs
            .with_untracked(|tabs| tabs.iter().map(|tab| tab.pane).max())
            .and_then(|max| max.checked_add(1))
            .unwrap_or(pane.saturating_add(1));
        self.open_browser(destination, &session, selected.path.get_untracked());
    }

    pub fn persist(self) {
        let id = self.id.get_value();
        let active = self.active.get_untracked();
        let tabs = self.tabs.with_untracked(|tabs| {
            tabs.iter()
                .enumerate()
                .map(|(index, tab)| TabModel {
                    id: tab.id.clone(),
                    window_id: id.clone(),
                    kind: tab.kind.clone(),
                    session_id: Some(tab.session.clone()),
                    path: Some(tab.path.get_untracked()),
                    sort_index: index as i32,
                    active: active
                        .get(&tab.pane)
                        .is_some_and(|active| active == &tab.id),
                    pane: normalize_pane(&tab.pane.to_string()),
                })
                .collect::<Vec<_>>()
        });
        let _ = self
            .saved
            .with_value(|saved| saved.send(super::layout::persistable(&tabs)));
    }

    pub fn refresh_sessions(self) {
        let core = self.core();
        self.run(async move { core.sessions().await }, move |sessions| {
            self.app.sessions.set(sessions);
            self.reload();
        });
    }

    pub fn answer_host(self, trust: bool) {
        let Some(info) = self
            .host_questions
            .with_untracked(|pending| pending.front().map(|question| question.info.clone()))
        else {
            return;
        };
        let questions = self
            .host_questions
            .try_update(|pending| {
                let mut answers = Vec::new();
                let mut remaining = VecDeque::new();
                for question in std::mem::take(pending) {
                    if question.info == info {
                        answers.push(question.answer);
                    } else {
                        remaining.push_back(question);
                    }
                }
                *pending = remaining;
                answers
            })
            .unwrap_or_default();
        if !trust {
            for answer in questions {
                let _ = answer.send(false);
            }
            return;
        }
        let core = self.core();
        self.scope(async move {
            let result = background(async move { core.trust_host(&info).await }).await;
            let approved = result.is_ok();
            if let Err(error) = result {
                self.error(error.to_string());
            }
            for answer in questions {
                let _ = answer.send(approved);
            }
        });
    }

    fn follow_core(self) {
        let core = self.core();
        let mut tasks = core.engine.subscribe();
        spawn_local(async move {
            loop {
                let view = tasks.borrow_and_update().clone();
                self.publish_tasks(view);
                if tasks.changed().await.is_err() {
                    break;
                }
            }
        });
        self.scope(async move {
            let mut changes = core.browse_generation();
            let mut failures = core.task_failure_cursor();
            let mut timer = tokio::time::interval(Duration::from_millis(200));
            loop {
                timer.tick().await;
                let next = core.browse_generation();
                if next != changes {
                    changes = next;
                    self.reload();
                }
                let (cursor, notices) = core.task_failures_since(failures);
                failures = cursor;
                if let Some(message) = crate::format::failure_toast(&notices) {
                    self.error(message);
                }
                let prompt = core.prompt();
                if self.prompt.with_untracked(|shown| shown != &prompt) {
                    self.prompt.set(prompt);
                }
                if self.host_questions.with_untracked(|pending| {
                    pending.iter().any(|question| question.answer.is_closed())
                }) {
                    self.host_questions
                        .update(|pending| pending.retain(|question| !question.answer.is_closed()));
                }
            }
        });
    }

    pub fn refresh_tasks(self) {
        self.publish_tasks(self.core().engine.subscribe().borrow().clone());
    }

    fn publish_tasks(self, tasks: Arc<[TaskView]>) {
        let (changed, finished) = self.tasks.with_untracked(|previous| {
            if Arc::ptr_eq(previous, &tasks) {
                return (false, false);
            }
            let finished = completed_since(previous, &tasks);
            (true, finished)
        });
        if changed {
            self.tasks.set(tasks);
        }
        if finished {
            self.reload();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PaneMove {
    source: u32,
    destination: u32,
    source_empty: bool,
}

fn move_tab_to_new_pane(
    tabs: &mut [Tab],
    active: &mut BTreeMap<u32, String>,
    id: &str,
) -> Option<PaneMove> {
    let at = tabs.iter().position(|tab| tab.id == id)?;
    let source = tabs[at].pane;
    // Replacing the only pane would leave the layout looking exactly the same.
    if tabs.len() == 1 || !matches!(tabs[at].kind.as_str(), TAB_BROWSER | TAB_TERMINAL) {
        return None;
    }
    let destination = tabs.iter().map(|tab| tab.pane).max()?.checked_add(1)?;
    tabs[at].pane = destination;
    let replacement = tabs[at + 1..]
        .iter()
        .chain(tabs[..at].iter().rev())
        .find(|tab| tab.pane == source);
    match replacement {
        None => {
            active.remove(&source);
        }
        Some(tab) if active.get(&source).is_none_or(|active| active == id) => {
            active.insert(source, tab.id.clone());
        }
        _ => {}
    }
    active.insert(destination, id.into());
    Some(PaneMove {
        source,
        destination,
        source_empty: replacement.is_none(),
    })
}

fn move_tab_to(
    tabs: &mut Vec<Tab>,
    active: &mut BTreeMap<u32, String>,
    id: &str,
    destination: u32,
    before: Option<&str>,
) -> Option<PaneMove> {
    if before == Some(id) {
        return None;
    }
    let at = tabs.iter().position(|tab| tab.id == id)?;
    let source = tabs[at].pane;
    let valid_dest = match before {
        Some(target) => tabs
            .iter()
            .any(|tab| tab.id == target && tab.pane == destination),
        None => tabs.iter().any(|tab| tab.pane == destination),
    };
    if !valid_dest {
        return None;
    }

    if source == destination {
        let pane_order: Vec<&str> = tabs
            .iter()
            .filter(|tab| tab.pane == source)
            .map(|tab| tab.id.as_str())
            .collect();
        let current = pane_order.iter().position(|&candidate| candidate == id)?;
        let no_change = match before {
            Some(target) => pane_order.get(current + 1) == Some(&target),
            None => current + 1 == pane_order.len(),
        };
        if no_change {
            return None;
        }
        let tab = tabs.remove(at);
        let insert_at = match before {
            Some(target) => tabs.iter().position(|tab| tab.id == target)?,
            None => tabs
                .iter()
                .rposition(|tab| tab.pane == destination)
                .map_or(tabs.len(), |last| last + 1),
        };
        tabs.insert(insert_at, tab);
        active.insert(destination, id.into());
        return Some(PaneMove {
            source,
            destination,
            source_empty: false,
        });
    }

    let replacement = tabs[at + 1..]
        .iter()
        .chain(tabs[..at].iter().rev())
        .find(|tab| tab.pane == source)
        .map(|tab| tab.id.clone());
    let mut tab = tabs.remove(at);
    tab.pane = destination;
    let insert_at = match before {
        Some(target) => tabs.iter().position(|tab| tab.id == target)?,
        None => tabs
            .iter()
            .rposition(|tab| tab.pane == destination)
            .map_or(tabs.len(), |last| last + 1),
    };
    tabs.insert(insert_at, tab);
    match &replacement {
        None => {
            active.remove(&source);
        }
        Some(next_id) if active.get(&source).is_none_or(|current| current == id) => {
            active.insert(source, next_id.clone());
        }
        _ => {}
    }
    active.insert(destination, id.into());
    Some(PaneMove {
        source,
        destination,
        source_empty: replacement.is_none(),
    })
}

// Receivers may skip an intermediate snapshot, so a task seen for the first time as
// completed still invalidates a directory listing.
fn completed_since(previous: &[TaskView], now: &[TaskView]) -> bool {
    let completed: BTreeSet<_> = previous
        .iter()
        .filter(|task| task.status == xsftp_core::TASK_COMPLETED)
        .map(|task| task.id.as_str())
        .collect();
    now.iter().any(|task| {
        task.status == xsftp_core::TASK_COMPLETED && !completed.contains(task.id.as_str())
    })
}

fn next_id() -> String {
    static ID: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "tab-{}-{}",
        now.as_nanos(),
        ID.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use xsftp_core::{TASK_COMPLETED, TASK_FAILED, TASK_RUNNING};

    #[test]
    fn moving_the_active_tab_keeps_its_identity_and_selects_its_neighbor() {
        let home = Tab::new(TAB_BROWSER, 0, LOCAL_SESSION_ID, "/home".into());
        let moved = Tab::new(TAB_BROWSER, 0, "remote", "/srv".into());
        let files = Tab::new(TAB_BROWSER, 0, "other", "/files".into());
        let other = Tab::new(TAB_BROWSER, 2, LOCAL_SESSION_ID, "/tmp".into());
        let mut active = BTreeMap::from([(0, moved.id.clone()), (2, other.id.clone())]);
        let mut tabs = [home, moved.clone(), files.clone(), other.clone()];

        assert_eq!(
            move_tab_to_new_pane(&mut tabs, &mut active, &moved.id),
            Some(PaneMove {
                source: 0,
                destination: 3,
                source_empty: false
            }),
        );
        assert_eq!(
            active,
            BTreeMap::from([(0, files.id), (2, other.id), (3, moved.id.clone())])
        );
        assert_eq!(tabs.iter().filter(|tab| tab.id == moved.id).count(), 1);
        assert_eq!(tabs[1].pane, 3);
        moved.path.set("/srv/current".into());
        assert_eq!(tabs[1].path.get_untracked(), "/srv/current");
    }

    #[test]
    fn moving_an_inactive_tab_keeps_the_original_pane_selection() {
        let home = Tab::new(TAB_BROWSER, 0, LOCAL_SESSION_ID, "/home".into());
        let moved = Tab::new(TAB_TERMINAL, 0, "remote", "/srv".into());
        let mut active = BTreeMap::from([(0, home.id.clone())]);
        let mut tabs = [home.clone(), moved.clone()];

        assert!(move_tab_to_new_pane(&mut tabs, &mut active, &moved.id).is_some());
        assert_eq!(active, BTreeMap::from([(0, home.id), (1, moved.id)]));
    }

    #[test]
    fn moving_the_last_tab_removes_its_empty_source_but_cannot_create_an_empty_workspace() {
        let home = Tab::new(TAB_BROWSER, 1, LOCAL_SESSION_ID, "/home".into());
        let moved = Tab::new(TAB_TERMINAL, 0, "remote", "/srv".into());
        let mut active = BTreeMap::from([(0, moved.id.clone()), (1, home.id.clone())]);
        let mut tabs = [moved.clone(), home.clone()];

        assert_eq!(
            move_tab_to_new_pane(&mut tabs, &mut active, &moved.id),
            Some(PaneMove {
                source: 0,
                destination: 2,
                source_empty: true
            }),
        );
        assert_eq!(
            active,
            BTreeMap::from([(1, home.id.clone()), (2, moved.id)])
        );

        let mut tabs = [home.clone()];
        let mut active = BTreeMap::from([(1, home.id.clone())]);
        assert_eq!(move_tab_to_new_pane(&mut tabs, &mut active, &home.id), None);
        assert_eq!(active, BTreeMap::from([(1, home.id)]));
        assert_eq!(tabs[0].pane, 1);
    }

    #[test]
    fn move_tab_to_reorders_within_a_pane_and_ignores_no_ops() {
        let a = Tab::new(TAB_BROWSER, 0, LOCAL_SESSION_ID, "/a".into());
        let b = Tab::new(TAB_BROWSER, 0, LOCAL_SESSION_ID, "/b".into());
        let c = Tab::new(TAB_TERMINAL, 0, "remote", "/c".into());
        let mut active = BTreeMap::from([(0, a.id.clone())]);
        let mut tabs = vec![a.clone(), b.clone(), c.clone()];

        // Already before `b` and `c` already at end: no-op.
        assert_eq!(
            move_tab_to(&mut tabs, &mut active, &a.id, 0, Some(&b.id)),
            None
        );
        assert_eq!(move_tab_to(&mut tabs, &mut active, &c.id, 0, None), None);

        // Move `a` to the end of pane 0.
        assert_eq!(
            move_tab_to(&mut tabs, &mut active, &a.id, 0, None),
            Some(PaneMove {
                source: 0,
                destination: 0,
                source_empty: false,
            })
        );
        let ids: Vec<_> = tabs.iter().map(|tab| tab.id.as_str()).collect();
        assert_eq!(ids, vec![b.id.as_str(), c.id.as_str(), a.id.as_str()]);

        // Move `a` back before `c`.
        assert!(move_tab_to(&mut tabs, &mut active, &a.id, 0, Some(&c.id)).is_some());
        let ids: Vec<_> = tabs.iter().map(|tab| tab.id.as_str()).collect();
        assert_eq!(ids, vec![b.id.as_str(), a.id.as_str(), c.id.as_str()]);
        assert_eq!(active.get(&0).map(String::as_str), Some(a.id.as_str()));
    }

    #[test]
    fn move_tab_to_moves_across_panes_at_exact_slot_and_cleans_empty_source() {
        let a = Tab::new(TAB_BROWSER, 0, LOCAL_SESSION_ID, "/a".into());
        let b = Tab::new(TAB_BROWSER, 1, "remote", "/b".into());
        let c = Tab::new(TAB_TERMINAL, 1, "remote", "/c".into());
        let mut active = BTreeMap::from([(0, a.id.clone()), (1, b.id.clone())]);
        let mut tabs = vec![a.clone(), b.clone(), c.clone()];

        // Move `a` from pane 0 into pane 1 right before `c`; pane 0 becomes empty.
        assert_eq!(
            move_tab_to(&mut tabs, &mut active, &a.id, 1, Some(&c.id)),
            Some(PaneMove {
                source: 0,
                destination: 1,
                source_empty: true,
            })
        );
        let pane1: Vec<_> = tabs
            .iter()
            .filter(|tab| tab.pane == 1)
            .map(|tab| tab.id.as_str())
            .collect();
        assert_eq!(pane1, vec![b.id.as_str(), a.id.as_str(), c.id.as_str()]);
        assert_eq!(active, BTreeMap::from([(1, a.id)]));
    }

    fn task(id: &str, status: &str) -> TaskView {
        TaskView {
            id: id.into(),
            status: status.into(),
            parent_id: None,
            op: String::new(),
            source_session_id: String::new(),
            source_name: String::new(),
            source_path: String::new(),
            dest_session_id: String::new(),
            dest_name: String::new(),
            dest_path: String::new(),
            is_dir: false,
            total_bytes: None,
            cached_bytes: 0,
            written_bytes: 0,
            speed_bps: 0,
            error: None,
        }
    }

    #[test]
    fn a_completion_triggers_a_reload_even_if_the_running_snapshot_was_skipped() {
        let old = [task("first", TASK_COMPLETED), task("second", TASK_RUNNING)];
        let updated = [task("first", TASK_COMPLETED), task("third", TASK_COMPLETED)];
        assert!(completed_since(&old, &updated));
        assert!(!completed_since(&updated, &updated));
        assert!(!completed_since(&old, &[task("second", TASK_FAILED)]));
    }

    #[test]
    fn closing_extra_window_deletes_it_while_last_window_or_app_exit_keeps_it() {
        let mut open = BTreeSet::from(["win-1".to_string(), "win-2".to_string()]);
        // Closing one of two open windows removes it from storage.
        assert!(should_delete_closed_window(&mut open, "win-1", false));
        // Closing the final remaining window preserves it for the next launch.
        assert!(!should_delete_closed_window(&mut open, "win-2", false));

        // Closing during full app exit keeps windows intact.
        let mut open = BTreeSet::from(["win-1".to_string(), "win-2".to_string()]);
        assert!(!should_delete_closed_window(&mut open, "win-1", true));
    }
}
