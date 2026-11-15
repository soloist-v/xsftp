use std::{sync::Arc, time::Duration};

use tokio_util::sync::CancellationToken;
use xsftp_core::{
    monitor::{Sampler, Stats},
    Core, Session,
};
use zgui::prelude::*;
use zgui_ui::prelude::*;

use super::{
    icon,
    state::{verify_host, HostRequests, Workbench},
    AppearanceProps, STYLE,
};
use crate::format::{format_bytes, format_duration, format_speed};

pub fn open(app: Workbench, session: Session) {
    let windows = use_windows();
    let core = app.core();
    let hosts = app.hosts.get_value();
    let title = format!("{} · 服务器监控", session.name);
    windows.open(
        WindowOptions::new(title)
            .with_size(480.0, 545.0)
            .with_min_size(330.0, 300.0)
            .with_level(WindowLevel::AlwaysOnTop)
            .with_icon(icon())
            .with_stylesheet(STYLE),
        move || {
            let (core, hosts, session) = (core.clone(), hosts.clone(), session.clone());
            view! { Appearance { Monitor(core = core, hosts = hosts, session = session) } }
        },
    );
}

#[component]
fn Monitor(core: Arc<Core>, hosts: HostRequests, session: Session) -> impl IntoView {
    let data = RwSignal::new_local(None::<Stats>);
    let message = RwSignal::new_local("正在读取服务器信息…".to_string());
    let stop = CancellationToken::new();
    let cancel = stop.clone();
    on_cleanup_local(move || cancel.cancel());
    let (updates, mut receiver) =
        tokio::sync::watch::channel::<Result<Stats, String>>(Err("正在连接…".into()));
    let session_id = session.id;
    crate::runtime::runtime().spawn(async move {
        let run = async {
            let mut timer = tokio::time::interval(Duration::from_secs(2));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let connect = verify_host(&core, &hosts, || core.open_monitor(&session_id)).await;
                let monitor = match connect {
                    Ok(monitor) => monitor,
                    Err(error) => {
                        let retry = !matches!(
                            error,
                            xsftp_core::Error::Cancelled | xsftp_core::Error::MonitorUnsupported
                        );
                        let _ = updates.send_replace(Err(error.to_string()));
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
                            let _ = updates.send_replace(Ok(sampler.update(sample)));
                        }
                        Err(error) => {
                            let _ = updates.send_replace(Err(error.to_string()));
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
                Ok(stats) => {
                    data.set(Some(stats));
                    message.set(String::new());
                }
                Err(err) => message.set(err),
            }
        }
    });
    let title = session.name;
    let stats = move || data.get().unwrap_or_default();
    view! {
        column(class = "monitor-window") {
            column(class = "monitor-header") {
                text(class = "section-title") { {title} }
                text(class = "muted") {{move || {
                    let system = stats().system;
                    if system.hostname.is_empty() { "服务器监控".into() }
                    else { format!("{} · {}", system.hostname, system.system) }
                }}}
            }
            ScrollArea(class = "monitor-scroll", label = "服务器状态") {
                column(class = "monitor-content") {
                    text(class = "error-text") {{move || message.get()}}
                    row(class = "monitor-meta") {
                        text {{move || format!("{} 核", stats().logical_cpus)}}
                        spacer()
                        text(class = "muted") {{move || format!("运行时间 {}", format_duration(stats().uptime_seconds as u64))}}
                    }
                    Meter(label = "CPU", value = Signal::derive_local(move || stats().cpu_percent),
                        description = Signal::derive_local(move || {
                            let system = stats().system;
                            format!("{}  {}", system.arch, system.cpu_model)
                        }))
                    Meter(label = "内存", value = Signal::derive_local(move || stats().memory.as_ref().filter(|mem| mem.total > 0)
                        .map(|mem| 100.0 * mem.used as f64 / mem.total as f64)),
                        description = Signal::derive_local(move || stats().memory.as_ref().map(|mem|
                            format!("{} / {}", format_bytes(mem.used), format_bytes(mem.total))).unwrap_or_default()))
                    text(class = "field-label") { "文件系统" }
                    for mount in move || stats().disks.into_iter().map(|disk| disk.mount).collect::<Vec<_>>(), key = |mount: &String| mount.clone() {
                        Disk(mount = mount, stats = data)
                    }
                    text(class = "field-label") { "网络接口" }
                    for name in move || stats().networks.into_iter().map(|net| net.name).collect::<Vec<_>>(), key = |name: &String| name.clone() {
                        Interface(name = name, stats = data)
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
