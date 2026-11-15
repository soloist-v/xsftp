//! Non-modal, session-bound server widgets. Their workers stop on unmount.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dioxus::prelude::*;
use tokio::sync::{mpsc, watch, Notify};
use tokio_util::sync::CancellationToken;
use xsftp_core::monitor::{MonitorConnection, Sampler, Stats};
use xsftp_core::{Error, PROTOCOL_SFTP};

use super::select::{Choice, Select};
use super::state::{host_key_requests, set_alive, Shell, TerminalHostKey};
use crate::format::{format_bytes, format_duration};
use crate::i18n::t;
use crate::runtime::{core, runtime};

pub fn open_monitor(mut shell: Shell, session_id: &str) {
    if !shell
        .sessions
        .peek()
        .iter()
        .any(|session| session.id == session_id && session.protocol == PROTOCOL_SFTP)
    {
        return;
    }
    if !shell.monitors.peek().iter().any(|id| id == session_id) {
        shell.monitors.write().push(session_id.to_string());
    }
    let id = session_id.to_string();
    spawn(async move {
        let eval = dioxus::document::eval(
            r#"
            const id = await dioxus.recv();
            requestAnimationFrame(() => {
                const el = [...document.querySelectorAll('.monitor-window')].find(el => el.dataset.monitorSession === id);
                if (el) window.__xsftpMonitorFront?.(el);
            });
        "#,
        );
        let _ = eval.send(id);
    });
}

#[component]
pub fn MonitorLayer() -> Element {
    let mut shell = use_context::<Shell>();
    use_effect(move || {
        let sessions = shell.sessions.read();
        let retained: Vec<_> = shell
            .monitors
            .peek()
            .iter()
            .filter(|id| {
                sessions
                    .iter()
                    .any(|session| &session.id == *id && session.protocol == PROTOCOL_SFTP)
            })
            .cloned()
            .collect();
        if retained != *shell.monitors.peek() {
            shell.monitors.set(retained);
        }
    });
    let sessions = shell.sessions.read().clone();
    rsx! {
        div { class: "monitor-layer",
            for id in shell.monitors.read().clone() {
                if let Some(session) = sessions.iter().find(|session| session.id == id && session.protocol == PROTOCOL_SFTP) {
                    MonitorWindow { key: "{id}", session_id: id.clone(), name: session.name.clone(), endpoint: session.endpoint() }
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Status {
    Connecting,
    Live,
    Offline(String),
    Stopped(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Update {
    data: Option<Stats>,
    status: Status,
}

#[derive(Clone)]
struct Control {
    interval: Arc<AtomicU64>,
    refresh: Arc<Notify>,
    cancel: CancellationToken,
}

async fn connect(
    id: &str,
    host_keys: &mpsc::UnboundedSender<TerminalHostKey>,
) -> xsftp_core::Result<MonitorConnection> {
    loop {
        match core().open_monitor(id).await {
            Err(Error::HostKeyUntrusted(info)) => {
                let (reply, answer) = tokio::sync::oneshot::channel();
                if host_keys.send(TerminalHostKey { info, reply }).is_err()
                    || !answer.await.unwrap_or(false)
                {
                    return Err(Error::Cancelled);
                }
            }
            result => return result,
        }
    }
}

async fn poll(
    id: String,
    control: Control,
    tx: watch::Sender<Update>,
    host_keys: mpsc::UnboundedSender<TerminalHostKey>,
) {
    let mut connection = None;
    let mut sampler = Sampler::default();
    let mut last_full = None::<Instant>;
    let mut last_data = None;
    let mut generation = core().session_generation();
    let mut failures = 0u32;
    loop {
        let current_generation = core().session_generation();
        if current_generation != generation {
            generation = current_generation;
            connection = None;
            last_data = None;
        }
        let result = async {
            if connection.is_none() {
                tx.send_replace(Update {
                    data: last_data.clone(),
                    status: Status::Connecting,
                });
                connection = Some(connect(&id, &host_keys).await?);
                sampler = Sampler::default();
                last_full = None;
            }
            let full = last_full.is_none_or(|stamp| stamp.elapsed() >= Duration::from_secs(10));
            let sample = connection
                .as_ref()
                .expect("connected monitor")
                .sample(full)
                .await?;
            if full {
                last_full = Some(Instant::now());
            }
            Ok::<_, Error>(sampler.update(sample))
        }
        .await;
        let delay = match result {
            Ok(stats) => {
                failures = 0;
                last_data = Some(stats);
                tx.send_replace(Update {
                    data: last_data.clone(),
                    status: Status::Live,
                });
                Duration::from_secs(control.interval.load(Ordering::Relaxed))
            }
            Err(error) => {
                connection = None;
                let stopped = matches!(error, Error::MonitorUnsupported | Error::Cancelled | Error::Auth);
                let status = if stopped {
                    Status::Stopped(error.to_string())
                } else {
                    Status::Offline(error.to_string())
                };
                tx.send_replace(Update {
                    data: last_data.clone(),
                    status,
                });
                if stopped {
                    loop {
                        tokio::select! {
                            _ = control.refresh.notified() => break,
                            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                                if core().session_generation() != generation { break; }
                            }
                        }
                    }
                    continue;
                }
                failures = failures.saturating_add(1);
                Duration::from_secs((1u64 << failures.min(5)).min(30))
            }
        };
        tokio::select! {
            _ = tokio::time::sleep(delay) => {},
            _ = control.refresh.notified() => {},
        }
    }
}

#[component]
fn MonitorWindow(session_id: String, name: String, endpoint: String) -> Element {
    let mut shell = use_context::<Shell>();
    let mut collapsed = use_signal(|| false);
    let mut interval = use_signal(|| 2u64);
    let mut interface = use_signal(String::new);
    let update = use_signal(|| Update {
        data: None,
        status: Status::Connecting,
    });
    let id = session_id.clone();
    let control = use_hook(|| {
        let control = Control {
            interval: Arc::new(AtomicU64::new(2)),
            refresh: Arc::new(Notify::new()),
            cancel: CancellationToken::new(),
        };
        let (tx, mut rx) = watch::channel(update.peek().clone());
        let worker = control.clone();
        let host_keys = host_key_requests(shell);
        runtime().spawn(async move {
            tokio::select! {
                biased;
                _ = worker.cancel.cancelled() => {},
                _ = poll(id, worker.clone(), tx, host_keys) => {},
            }
        });
        spawn(async move {
            while rx.changed().await.is_ok() {
                let value = rx.borrow_and_update().clone();
                set_alive(update, value);
            }
        });
        control
    });
    let stop = control.cancel.clone();
    use_drop(move || stop.cancel());
    let current = update.read().clone();
    let stats = current.data.clone().unwrap_or_default();
    let stale = !matches!(current.status, Status::Live);
    let status_text = match &current.status {
        Status::Connecting => t("monitor.connecting").to_string(),
        Status::Live if stats.cpu_percent.is_none() => t("monitor.sampling").to_string(),
        Status::Live => t("monitor.live").to_string(),
        Status::Offline(error) | Status::Stopped(error) => error.clone(),
    };
    let cpu = stats
        .cpu_percent
        .map(|value| format!("{value:.1}%"))
        .unwrap_or_else(|| "—".into());
    let cores = if stats.logical_cpus == 0 {
        "—".into()
    } else {
        format!("{} 逻辑核", stats.logical_cpus)
    };
    let ram_percent = stats
        .memory
        .as_ref()
        .map(|memory| 100.0 * memory.used as f64 / memory.total as f64);
    let ram = ram_percent
        .map(|value| format!("{value:.1}%"))
        .unwrap_or_else(|| "—".into());
    let ram_detail = stats
        .memory
        .as_ref()
        .map(|memory| {
            format!(
                "{} / {}",
                format_bytes(memory.used),
                format_bytes(memory.total)
            )
        })
        .unwrap_or_else(|| "—".into());
    let choices = stats
        .networks
        .iter()
        .map(|network| Choice {
            value: network.name.clone(),
            label: network.name.clone(),
        })
        .collect::<Vec<_>>();
    let selected = stats
        .networks
        .iter()
        .find(|network| network.name == interface())
        .or_else(|| {
            stats
                .networks
                .iter()
                .find(|network| Some(&network.name) == stats.default_interface.as_ref())
        })
        .or_else(|| stats.networks.first());
    let selected_name = selected
        .map(|network| network.name.clone())
        .unwrap_or_default();
    let receive = selected
        .and_then(|network| network.receive_bps)
        .map(|bytes| format!("{}/s", format_bytes(bytes)))
        .unwrap_or_else(|| "—".into());
    let transmit = selected
        .and_then(|network| network.transmit_bps)
        .map(|bytes| format!("{}/s", format_bytes(bytes)))
        .unwrap_or_else(|| "—".into());
    let refresh = control.refresh.clone();
    let close_id = session_id.clone();
    let uptime = current
        .data
        .as_ref()
        .map(|stats| format_duration(stats.uptime_seconds as u64))
        .unwrap_or_else(|| "—".into());
    let title = format!("{} · {name}", t("monitor.title"));
    rsx! {
        section {
            class: if stale { "monitor-window monitor-stale" } else { "monitor-window" },
            "data-monitor-session": "{session_id}", role: "region", "aria-label": "{title}",
            "data-monitor-collapsed": "{collapsed()}",
            onmounted: move |_| { let _ = dioxus::document::eval(include_str!("monitor.js")); },
            onmousedown: |event| event.stop_propagation(),
            header { class: "monitor-head", tabindex: "0", title: "拖动标题栏移动；方向键微调位置",
                div { class: "monitor-heading",
                    strong { "{name}" }
                    small { class: "muted", title: "{endpoint}", "{endpoint}" }
                }
                button { class: "monitor-icon", title: if collapsed() { t("monitor.expand") } else { t("monitor.collapse") },
                    "aria-label": if collapsed() { t("monitor.expand") } else { t("monitor.collapse") }, "aria-expanded": "{!collapsed()}",
                    onclick: move |_| collapsed.set(!collapsed()),
                    svg { width: "16", height: "16", view_box: "0 0 20 20", fill: "none", stroke: "currentColor", stroke_width: "1.5",
                        path { d: if collapsed() { "M5 7l5 5 5-5" } else { "M5 12l5-5 5 5" } }
                    }
                }
                button { class: "monitor-icon", title: t("monitor.close"), "aria-label": t("monitor.close"),
                    onclick: move |_| shell.monitors.write().retain(|id| id != &close_id),
                    svg { width: "16", height: "16", view_box: "0 0 20 20", fill: "none", stroke: "currentColor", stroke_width: "1.5", path { d: "M5 5l10 10M15 5L5 15" } }
                }
            }
            div { class: "monitor-body", hidden: collapsed(),
                div { class: "monitor-system",
                    strong { title: "{stats.system.kernel}", "{stats.system.system}" }
                    span { class: "muted", "{stats.system.hostname} · {stats.system.arch}" }
                }
                div { class: "monitor-metrics",
                    {metric(t("monitor.cpu"), cpu, cores, stats.cpu_percent)}
                    {metric(t("monitor.ram"), ram, ram_detail, ram_percent)}
                }
                if !stats.system.cpu_model.is_empty() {
                    div { class: "monitor-model muted", title: "{stats.system.cpu_model}", "{stats.system.cpu_model}" }
                }
                div { class: "monitor-network-head",
                    span { class: "muted", {t("monitor.network")} }
                    if !choices.is_empty() { Select { value: selected_name, choices, on_change: move |value| interface.set(value) } }
                }
                if stats.networks.is_empty() {
                    p { class: "muted monitor-empty", {t("monitor.no_network")} }
                } else {
                    div { class: "monitor-network",
                        div { span { class: "muted", {t("monitor.receive")} } strong { "{receive}" } }
                        div { span { class: "muted", {t("monitor.transmit")} } strong { "{transmit}" } }
                    }
                }
                div { class: "monitor-disks",
                    span { class: "muted", {t("monitor.disk")} }
                    if stats.disks.is_empty() { p { class: "muted monitor-empty", {t("monitor.no_disk")} } }
                    div { class: "monitor-disk-list",
                        for disk in stats.disks {
                            div { class: "monitor-disk", key: "{disk.mount}",
                                div { span { title: "{disk.mount}", "{disk.mount}" } strong { "{disk.percent:.0}%" } }
                                div { class: "monitor-meter", span { style: "width: {disk.percent}%;" } }
                                small { class: "muted", "{format_bytes(disk.used)} / {format_bytes(disk.total)}" }
                            }
                        }
                    }
                }
                div { class: "monitor-uptime muted", span { {t("monitor.uptime")} } span { "{uptime}" } }
            }
            footer { hidden: collapsed(),
                div { class: "monitor-status", title: "{status_text}",
                    span { class: if stale { "monitor-dot" } else { "monitor-dot live" } }
                    span { role: "status", if stale && current.data.is_some() { {t("monitor.stale")} " · " } "{status_text}" }
                    button { class: "monitor-icon", title: t("monitor.retry"), "aria-label": t("monitor.retry"), onclick: move |_| refresh.notify_one(), "↻" }
                }
                div { class: "monitor-interval", "aria-label": t("monitor.interval"),
                    small { class: "muted", {t("monitor.interval")} }
                    for seconds in [1u64, 2, 5, 10] {
                        button { class: if interval() == seconds { "current" } else { "" }, "aria-label": "每 {seconds} 秒刷新", "aria-pressed": "{interval() == seconds}",
                            onclick: { let control = control.clone(); move |_| {
                                interval.set(seconds);
                                control.interval.store(seconds, Ordering::Relaxed);
                                control.refresh.notify_one();
                            } },
                            "{seconds}s"
                        }
                    }
                }
            }
            for edge in ["n", "e", "s", "w", "ne", "nw", "sw"] {
                div { class: "monitor-resize-edge", "data-monitor-resize": edge, "aria-hidden": "true" }
            }
            button {
                class: "monitor-resize-edge monitor-resize-corner", "data-monitor-resize": "se", r#type: "button",
                title: "拖动调整大小；方向键微调", "aria-label": "调整监控窗口大小",
                svg { width: "14", height: "14", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.25",
                    path { d: "M4 12l8-8M8 12l4-4" }
                }
            }
        }
    }
}

fn metric(label: &str, value: String, detail: String, percent: Option<f64>) -> Element {
    let width = percent.unwrap_or(0.0).clamp(0.0, 100.0);
    rsx! {
        div { class: "monitor-metric",
            span { class: "muted", "{label}" }
            strong { "{value}" }
            div { class: "monitor-meter", span { style: "width: {width}%;" } }
            small { class: "muted", "{detail}" }
        }
    }
}
