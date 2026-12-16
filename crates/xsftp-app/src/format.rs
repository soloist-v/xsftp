pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Tooltip form: the short size plus the exact byte count.
pub fn format_bytes_exact(bytes: u64) -> String {
    let digits = bytes.to_string();
    let mut grouped = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if bytes < 1024 {
        crate::i18n::tf("{count} bytes", &[("count", grouped)])
    } else {
        crate::i18n::tf(
            "{size} ({bytes} bytes)",
            &[("size", format_bytes(bytes)), ("bytes", grouped)],
        )
    }
}

pub fn format_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        "—".into()
    } else {
        format!("{}/s", format_bytes(bytes_per_sec))
    }
}

/// Remaining time at the current speed. `None` when it cannot be known
/// (no speed yet, unknown total, or nothing left to transfer).
pub fn remaining_seconds(done: u64, total: Option<u64>, bytes_per_sec: u64) -> Option<u64> {
    let total = total.filter(|total| *total > 0)?;
    if bytes_per_sec == 0 || done >= total {
        return None;
    }
    let left = total - done;
    Some(left.div_ceil(bytes_per_sec))
}

pub fn format_remaining(done: u64, total: Option<u64>, bytes_per_sec: u64) -> String {
    match remaining_seconds(done, total, bytes_per_sec) {
        None => "—".into(),
        Some(secs) => format_duration(secs),
    }
}

pub fn format_duration(secs: u64) -> String {
    const DAY: u64 = 86_400;
    if secs >= 100 * DAY {
        return crate::i18n::tr(">99 days").into();
    }
    if secs >= DAY {
        return crate::i18n::tf(
            "{days}d {hours}h",
            &[
                ("days", (secs / DAY).to_string()),
                ("hours", (secs % DAY / 3600).to_string()),
            ],
        );
    }
    if secs >= 3600 {
        return crate::i18n::tf(
            "{hours}h {minutes}m",
            &[
                ("hours", (secs / 3600).to_string()),
                ("minutes", (secs % 3600 / 60).to_string()),
            ],
        );
    }
    if secs >= 60 {
        return crate::i18n::tf(
            "{minutes}m {seconds}s",
            &[
                ("minutes", (secs / 60).to_string()),
                ("seconds", (secs % 60).to_string()),
            ],
        );
    }
    crate::i18n::tf("{seconds}s", &[("seconds", secs.to_string())])
}

pub fn format_progress(done: u64, total: Option<u64>) -> String {
    match total {
        Some(total) if total > 0 => format!("{} / {}", format_bytes(done), format_bytes(total)),
        _ => format_bytes(done),
    }
}

/// `text` cut to `max` characters, with an ellipsis when something was dropped.
fn shorten(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept}…")
}

/// One toast for the task failures a window has not shown yet.
pub fn failure_toast(failures: &[xsftp_core::TaskFailure]) -> Option<String> {
    let first = failures.first()?;
    let op = crate::i18n::op_label(&first.op);
    let reason = shorten(&crate::i18n::message(&first.message), 100);
    Some(if failures.len() == 1 {
        crate::i18n::tf(
            "{operation} failed: {name} ({reason})",
            &[
                ("operation", op.to_string()),
                ("name", first.name.clone()),
                ("reason", reason),
            ],
        )
    } else {
        crate::i18n::tf(
            "{count} tasks failed. First: {operation} {name} ({reason})",
            &[
                ("count", failures.len().to_string()),
                ("operation", op.to_string()),
                ("name", first.name.clone()),
                ("reason", reason),
            ],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(op: &str, name: &str, message: &str) -> xsftp_core::TaskFailure {
        xsftp_core::TaskFailure {
            seq: 1,
            op: op.into(),
            name: name.into(),
            message: message.into(),
        }
    }

    #[test]
    fn failure_toast_names_the_task_and_the_reason() {
        assert_eq!(failure_toast(&[]), None);
        assert_eq!(
            failure_toast(&[failure("delete", "a.txt", "Permission denied")]).as_deref(),
            Some("Delete failed: a.txt (Permission denied)")
        );
        let many = [
            failure("copy", "x", "disk full"),
            failure("move", "y", "gone"),
        ];
        assert_eq!(
            failure_toast(&many).as_deref(),
            Some("2 tasks failed. First: Copy x (disk full)")
        );
        let long = "e".repeat(300);
        let toast = failure_toast(&[failure("weird", "n", &long)]).unwrap_or_default();
        assert!(toast.starts_with("Tasks failed: n ("));
        assert!(toast.chars().count() < 130);
        assert!(toast.contains('…'));
    }

    #[test]
    fn exact_size_groups_digits() {
        assert_eq!(format_bytes_exact(0), "0 bytes");
        assert_eq!(format_bytes_exact(999), "999 bytes");
        assert_eq!(format_bytes_exact(1024), "1.0 KB (1,024 bytes)");
        assert_eq!(format_bytes_exact(1_234_567), "1.2 MB (1,234,567 bytes)");
    }

    #[test]
    fn remaining_needs_speed_and_total() {
        assert_eq!(remaining_seconds(0, Some(1000), 100), Some(10));
        assert_eq!(remaining_seconds(995, Some(1000), 100), Some(1));
        assert_eq!(remaining_seconds(0, Some(1000), 0), None);
        assert_eq!(remaining_seconds(0, None, 100), None);
        assert_eq!(remaining_seconds(0, Some(0), 100), None);
        assert_eq!(remaining_seconds(1000, Some(1000), 100), None);
    }

    #[test]
    fn durations_use_two_units() {
        assert_eq!(format_duration(9), "9s");
        assert_eq!(format_duration(75), "1m 15s");
        assert_eq!(format_duration(3 * 3600 + 5 * 60), "3h 5m");
        assert_eq!(format_duration(2 * 86_400 + 3 * 3600), "2d 3h");
        assert_eq!(format_duration(200 * 86_400), ">99 days");
        assert_eq!(format_remaining(0, Some(1000), 0), "—");
    }
}
