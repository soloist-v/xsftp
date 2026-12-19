use crate::i18n::{live, live_title, localized, tf, tr};
use std::{sync::Arc, time::Duration};

use tokio_util::sync::CancellationToken;
use xsftp_core::{
    monitor::{Sampler, Stats},
    Core, Session,
};
use zgui::prelude::*;
use zgui::vocab::PointerButton;
use zgui_ui::prelude::*;
use zgui_ui_icons::{
    prelude::*,
    set::mark::{CROSS, MINUS, PLUS},
};

use super::state::{verify_host, HostRequests, Workbench};
use crate::format::{format_bytes, format_duration, format_speed};

const DEFAULT_WIDTH: f32 = 380.0;
const DEFAULT_HEIGHT: f32 = 480.0;
const MIN_WIDTH: f32 = 300.0;
const MIN_HEIGHT: f32 = 240.0;
const TITLE_BAR_HEIGHT: f32 = 42.0;

pub fn open(app: Workbench, session: Session) {
    let id = session.id.clone();
    app.monitors.update(|list| {
        if !list.iter().any(|item| item.id == id) {
            list.push(session);
        }
    });
    app.front_monitor.set(Some(id));
}

#[component]
pub fn MonitorPanels(container: NodeRef) -> impl IntoView {
    let app = Workbench::current();
    view! {
        for session in move || app.monitors.get(), key = |session: &Session| session.id.clone() {
            MonitorFloat(session = session, container = container)
        }
    }
}

#[derive(Clone, Copy)]
struct DragOffset {
    dx: f32,
    dy: f32,
}

#[derive(Clone, Copy)]
struct ResizeOrigin {
    pointer_x: f32,
    pointer_y: f32,
    width: f32,
    height: f32,
}

fn container_size(container: NodeRef) -> (f32, f32) {
    container
        .window_bounds()
        .map(|bounds| {
            let scale = container.scale().max(0.01);
            (bounds.size.width.0 / scale, bounds.size.height.0 / scale)
        })
        .unwrap_or((1100.0, 740.0))
}

#[component]
fn MonitorFloat(session: Session, container: NodeRef) -> impl IntoView {
    let app = Workbench::current();
    let session_id = StoredValue::new_local(session.id.clone());
    let index = app.monitors.with_untracked(|list| {
        list.iter()
            .position(|item| item.id == session.id)
            .unwrap_or(0)
    });
    let (win_w, win_h) = container_size(container);
    let cascade = (index % 5) as f32 * 24.0;
    let init_x = (win_w - DEFAULT_WIDTH - 20.0 - cascade).max(12.0);
    let init_y = (TITLE_BAR_HEIGHT + 12.0 + cascade).min((win_h - 160.0).max(TITLE_BAR_HEIGHT));

    let x = RwSignal::new(init_x);
    let y = RwSignal::new(init_y);
    let width = RwSignal::new(DEFAULT_WIDTH);
    let height = RwSignal::new(DEFAULT_HEIGHT);
    let minimized = RwSignal::new(false);
    let dragging = StoredValue::new_local(None::<DragOffset>);
    let resizing = StoredValue::new_local(None::<ResizeOrigin>);

    let bring_to_front = move || {
        app.front_monitor.set(Some(session_id.get_value()));
    };
    let close = move || {
        let id = session_id.get_value();
        app.monitors
            .update(|list| list.retain(|item| item.id != id));
        if app
            .front_monitor
            .with_untracked(|front| front.as_deref() == Some(id.as_str()))
        {
            let next = app
                .monitors
                .with_untracked(|list| list.last().map(|item| item.id.clone()));
            app.front_monitor.set(next);
        }
    };

    let core = app.core();
    let hosts = app.hosts.get_value();
    let is_front = move || {
        session_id.with_value(|id| {
            app.front_monitor
                .with(|front| front.as_deref() == Some(id.as_str()))
        })
    };

    view! {
        column(class = "monitor-floating",
            class:front = is_front,
            class:minimized = move || minimized.get(),
            style:left = move || Some(format!("{}px", x.get())),
            style:top = move || Some(format!("{}px", y.get())),
            style:width = move || Some(format!("{}px", width.get())),
            style:height = move || (!minimized.get()).then(|| format!("{}px", height.get())),
            on:pointer_down:capture = move |_| bring_to_front()
        ) {
            MonitorBody(
                core = core,
                hosts = hosts,
                session = session,
                minimized = minimized,
                on_drag_start = UnsyncCallback::new(move |pos: (f32, f32)| {
                    bring_to_front();
                    dragging.set_value(Some(DragOffset {
                        dx: pos.0 - x.get_untracked(),
                        dy: pos.1 - y.get_untracked(),
                    }));
                }),
                on_drag_move = UnsyncCallback::new(move |pos: (f32, f32)| {
                    if let Some(offset) = dragging.get_value() {
                        let (win_w, win_h) = container_size(container);
                        let next_x = (pos.0 - offset.dx).clamp(8.0, (win_w - 80.0).max(8.0));
                        let next_y = (pos.1 - offset.dy).clamp(TITLE_BAR_HEIGHT, (win_h - 48.0).max(TITLE_BAR_HEIGHT));
                        x.set(next_x);
                        y.set(next_y);
                    }
                }),
                on_drag_end = UnsyncCallback::new(move |()| dragging.set_value(None)),
                on_close = UnsyncCallback::new(move |()| close())
            )
            if move || !minimized.get() {
                box(class = "monitor-resize-handle", a11y:hidden = true,
                    on:pointer_down = move |event| {
                        if event.button == Some(PointerButton::Primary) && event.primary {
                            bring_to_front();
                            resizing.set_value(Some(ResizeOrigin {
                                pointer_x: event.position.x.0,
                                pointer_y: event.position.y.0,
                                width: width.get_untracked(),
                                height: height.get_untracked(),
                            }));
                            event.capture_pointer();
                            event.stop_propagation();
                        }
                    },
                    on:pointer_move = move |event| {
                        if let Some(origin) = resizing.get_value() {
                            let (win_w, win_h) = container_size(container);
                            let max_w = (win_w - x.get_untracked() - 8.0).max(MIN_WIDTH);
                            let max_h = (win_h - y.get_untracked() - 8.0).max(MIN_HEIGHT);
                            let next_w = (origin.width + event.position.x.0 - origin.pointer_x).clamp(MIN_WIDTH, max_w);
                            let next_h = (origin.height + event.position.y.0 - origin.pointer_y).clamp(MIN_HEIGHT, max_h);
                            width.set(next_w);
                            height.set(next_h);
                        }
                    },
                    on:pointer_up = move |event| {
                        if resizing.get_value().is_some() {
                            resizing.set_value(None);
                            event.release_pointer();
                        }
                    },
                    on:pointer_cancel = move |event| {
                        resizing.set_value(None);
                        event.release_pointer();
                    }
                ) {}
            }
        }
    }
}

#[derive(Clone)]
enum MonitorUpdate {
    Connecting,
    Stats(Stats),
    Error(String),
}

#[component]
fn MonitorBody(
    core: Arc<Core>,
    hosts: HostRequests,
    session: Session,
    minimized: RwSignal<bool>,
    on_drag_start: UnsyncCallback<(f32, f32)>,
    on_drag_move: UnsyncCallback<(f32, f32)>,
    on_drag_end: UnsyncCallback<()>,
    on_close: UnsyncCallback<()>,
) -> impl IntoView {
    let data = RwSignal::new_local(None::<Stats>);
    let connecting = RwSignal::new(true);
    let error = RwSignal::new_local(String::new());
    let stop = CancellationToken::new();
    let cancel = stop.clone();
    on_cleanup_local(move || cancel.cancel());
    let (updates, mut receiver) =
        tokio::sync::watch::channel::<MonitorUpdate>(MonitorUpdate::Connecting);
    let session_id = session.id;
    crate::runtime::runtime().spawn(async move {
        let run = async {
            let mut timer = tokio::time::interval(Duration::from_secs(2));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let connect = verify_host(&core, &hosts, || core.open_monitor(&session_id)).await;
                let monitor = match connect {
                    Ok(monitor) => monitor,
                    Err(err) => {
                        let retry = !matches!(
                            err,
                            xsftp_core::Error::Cancelled | xsftp_core::Error::MonitorUnsupported
                        );
                        let _ = updates.send_replace(MonitorUpdate::Error(err.to_string()));
                        if !retry {
                            return;
                        }
                        tokio::time::sleep(Duration::from_secs(4)).await;
                        continue;
                    }
                };
                let (mut sampler, mut tick) = (Sampler::default(), 0);
                loop {
                    timer.tick().await;
                    match monitor.sample(tick % 10 == 0).await {
                        Ok(sample) => {
                            let _ =
                                updates.send_replace(MonitorUpdate::Stats(sampler.update(sample)));
                        }
                        Err(err) => {
                            let _ = updates.send_replace(MonitorUpdate::Error(err.to_string()));
                            break;
                        }
                    }
                    tick += 1;
                }
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
        };
        tokio::select! {
            _ = stop.cancelled() => {},
            _ = run => {},
        }
    });
    spawn_local(async move {
        while receiver.changed().await.is_ok() {
            match receiver.borrow_and_update().clone() {
                MonitorUpdate::Connecting => {
                    connecting.set(true);
                    error.set(String::new());
                }
                MonitorUpdate::Stats(stats) => {
                    data.set(Some(stats));
                    connecting.set(false);
                    error.set(String::new());
                }
                MonitorUpdate::Error(err) => {
                    connecting.set(false);
                    error.set(err);
                }
            }
        }
    });
    let title = session.name;
    let stats = move || data.get().unwrap_or_default();
    let toggle_icon = Signal::derive_local(move || if minimized.get() { PLUS } else { MINUS });
    view! {
        row(class = "monitor-header",
            on:pointer_down = move |event| {
                if event.button == Some(PointerButton::Primary) && event.primary {
                    let _ = on_drag_start.try_run((event.position.x.0, event.position.y.0));
                    event.capture_pointer();
                    event.stop_propagation();
                }
            },
            on:pointer_move = move |event| {
                let _ = on_drag_move.try_run((event.position.x.0, event.position.y.0));
            },
            on:pointer_up = move |event| {
                let _ = on_drag_end.try_run(());
                event.release_pointer();
            },
            on:pointer_cancel = move |event| {
                let _ = on_drag_end.try_run(());
                event.release_pointer();
            }
        ) {
            column(class = "monitor-title") {
                text(class = "section-title one-line") { {title} }
                text(class = "muted one-line") {{localized(move || {
                    let system = stats().system;
                    if system.hostname.is_empty() { {tr("Server monitoring")}.into() }
                    else { format!("{} · {}", system.hostname, system.system) }
                })}}
            }
            row(class = "monitor-header-actions") {
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost,
                    a11y:label = localized(move || if minimized.get() { tr("Expand monitor panel") } else { tr("Collapse monitor panel") }),
                    attr:title = localized(move || Some(if minimized.get() { tr("Expand") } else { tr("Collapse") }.to_owned())),
                    on:pointer_down = move |event| event.stop_propagation(),
                    on:click = move |_| minimized.update(|value| *value = !*value)
                ) { Icon(icon = toggle_icon, size = IconSize::Sm) }
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost,
                    a11y:label = live("Close monitor panel"), attr:title = live_title("Close"),
                    on:pointer_down = move |event| event.stop_propagation(),
                    on:click = move |_| { let _ = on_close.try_run(()); }
                ) { Icon(icon = CROSS, size = IconSize::Sm) }
            }
        }
        if move || !minimized.get() {
            ScrollArea(class = "monitor-scroll", label = {tr("Server status")}) {
                column(class = "monitor-content") {
                    text(class = "error-text") {{move || error.get()}}
                    if move || data.with(Option::is_none) {
                        if move || connecting.get() {
                            text(class = "muted") { {live("Connecting and reading server information…")} }
                        }
                    } else {
                        row(class = "monitor-meta") {
                            text {{localized(move || tf("CPU cores: {count}", &[("count", stats().logical_cpus.to_string())]))}}
                            spacer()
                            text(class = "muted") {{localized(move || tf("Uptime: {duration}", &[("duration", format_duration(stats().uptime_seconds as u64))]))}}
                        }
                        {{localized(move || view! {
                            Meter(label = "CPU", value = Signal::derive_local(move || stats().cpu_percent),
                                description = Signal::derive_local(move || {
                                    let system = stats().system;
                                    format!("{}  {}", system.arch, system.cpu_model)
                                }))
                            Meter(label = {tr("Memory")}, value = Signal::derive_local(move || stats().memory.as_ref().filter(|mem| mem.total > 0)
                                .map(|mem| 100.0 * mem.used as f64 / mem.total as f64)),
                                description = Signal::derive_local(move || stats().memory.as_ref().map(|mem|
                                    format!("{} / {}", format_bytes(mem.used), format_bytes(mem.total))).unwrap_or_default()))
                        })}}
                        text(class = "field-label") { {live("Filesystems")} }
                        for mount in move || stats().disks.into_iter().map(|disk| disk.mount).collect::<Vec<_>>(), key = |mount: &String| mount.clone() {
                            Disk(mount = mount, stats = data)
                        }
                        text(class = "field-label") { {live("Network interfaces")} }
                        for name in move || stats().networks.into_iter().map(|net| net.name).collect::<Vec<_>>(), key = |name: &String| name.clone() {
                            Interface(name = name, stats = data)
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Meter(
    #[prop(into)] label: String,
    value: Signal<Option<f64>, LocalStorage>,
    description: Signal<String, LocalStorage>,
) -> impl IntoView {
    view! {
        column(class = "meter") {
            row {
                text { {label} }
                spacer()
                text(class = "muted") {{move || value.get().map(|value| format!("{value:.0}%")).unwrap_or_else(|| "—".into())}}
            }
            Progress(value = value, max = 100.0)
            text(class = "muted") {{move || description.get()}}
        }
    }
}

#[component]
fn Disk(mount: String, stats: RwSignal<Option<Stats>, LocalStorage>) -> impl IntoView {
    let key = StoredValue::new_local(mount.clone());
    let disk = move || {
        key.with_value(|key| {
            stats.with(|stats| {
                stats
                    .as_ref()?
                    .disks
                    .iter()
                    .find(|disk| &disk.mount == key)
                    .cloned()
            })
        })
    };
    view! {
        Meter(label = mount,
            value = Signal::derive_local(move || disk().map(|disk| disk.percent)),
            description = Signal::derive_local(move || disk().map(|disk| format!("{} / {}", format_bytes(disk.used), format_bytes(disk.total))).unwrap_or_default()))
    }
}

#[component]
fn Interface(name: String, stats: RwSignal<Option<Stats>, LocalStorage>) -> impl IntoView {
    let key = StoredValue::new_local(name.clone());
    let receive = move |upload: bool| {
        key.with_value(|key| {
            stats.with(|stats| {
                let net = stats
                    .as_ref()?
                    .networks
                    .iter()
                    .find(|net| &net.name == key)?;
                if upload {
                    net.transmit_bps
                } else {
                    net.receive_bps
                }
            })
        })
        .map(format_speed)
        .unwrap_or_else(|| "—".into())
    };
    view! {
        row(class = "interface") {
            text { {name} }
            spacer()
            text(class = "muted") {{move || format!("↓ {}    ↑ {}", receive(false), receive(true))}}
        }
    }
}
