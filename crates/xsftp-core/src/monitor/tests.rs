use super::*;

fn fixture(uptime: f64, user: u64, idle: u64, received: u64, sent: u64, full: bool) -> String {
    format!("login banner\n__XSFTP_MONITOR_1__\n__UPTIME__\n{uptime} 0.0\n__CPU__\ncpu {user} 0 0 {idle} 0 0 0 0 1000 500\ncpu0 0\ncpu1 0\n__MEMORY__\nMemTotal: 1000 kB\nMemAvailable: 400 kB\n__NETWORK__\nlo: 100 0 0 0 0 0 0 0 100 0 0 0 0 0 0 0\neth0: {received} 0 0 0 0 0 0 0 {sent} 0 0 0 0 0 0 0\n__ROUTE__\neth0 00000000 0100000A 0003 0 0 0 00000000 0 0 0\n{}__END__\n", if full {
        "__DISKS__\nFilesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vda 1000 450 500 48% /\n/dev/vdb 2000 1000 1000 50% /data with spaces\n__SYSTEM__\nPRETTY_NAME=\"Example Linux 1\"\n__HOST__\nserver-test\n__KERNEL__\n6.12-test\n__ARCH__\nx86_64\n__MODEL__\nExample CPU\n"
    } else { "" })
}

#[test]
fn samples_parse_units_mount_names_and_default_interface() {
    let mut sampler = Sampler::default();
    let first = sampler.update(parse(&fixture(10.0, 100, 900, 10_000, 20_000, true)).unwrap());
    assert_eq!(first.system.system, "Example Linux 1");
    assert_eq!(first.system.hostname, "server-test");
    assert_eq!(first.system.cpu_model, "Example CPU");
    assert_eq!(first.logical_cpus, 2);
    assert_eq!(
        first.memory,
        Some(MemoryUsage {
            total: 1_024_000,
            used: 614_400
        })
    );
    assert_eq!(first.disks.len(), 2);
    assert_eq!(first.disks[0].percent, 48.0);
    assert_eq!(first.disks[0].used, 450 * 1024);
    assert_eq!(first.disks[1].mount, "/data with spaces");
    assert_eq!(first.default_interface.as_deref(), Some("eth0"));
    assert_eq!(
        first.networks.len(),
        1,
        "loopback is not an external interface"
    );
    assert_eq!(first.cpu_percent, None);
    assert_eq!(first.networks[0].receive_bps, None);

    let next = sampler.update(parse(&fixture(12.0, 200, 1000, 14_000, 26_000, false)).unwrap());
    assert_eq!(
        next.cpu_percent,
        Some(50.0),
        "guest time must not be counted twice"
    );
    assert_eq!(next.networks[0].receive_bps, Some(2000));
    assert_eq!(next.networks[0].transmit_bps, Some(3000));
    assert_eq!(
        next.disks, first.disks,
        "live samples retain slow-changing information"
    );
    assert_eq!(next.system, first.system);
}

#[test]
fn reboot_duplicate_time_and_counter_resets_invalidate_rates() {
    let mut sampler = Sampler::default();
    sampler.update(parse(&fixture(10.0, 100, 900, 10_000, 20_000, true)).unwrap());
    for sample in [
        fixture(10.0, 200, 1000, 14_000, 26_000, false),
        fixture(1.0, 10, 90, 10, 20, true),
        fixture(2.0, 5, 80, 1, 2, false),
    ] {
        let stats = sampler.update(parse(&sample).unwrap());
        assert_eq!(stats.cpu_percent, None);
        assert_eq!(stats.networks[0].receive_bps, None);
        assert_eq!(stats.networks[0].transmit_bps, None);
    }
}

#[test]
fn zero_network_activity_is_zero_and_new_interfaces_need_a_baseline() {
    let mut sampler = Sampler::default();
    sampler.update(parse(&fixture(10.0, 100, 900, 10_000, 20_000, true)).unwrap());
    let text = fixture(11.0, 100, 1000, 10_000, 20_000, false).replace(
        "__ROUTE__",
        "eth1: 999999 0 0 0 0 0 0 0 999999 0 0 0 0 0 0 0\n__ROUTE__",
    );
    let stats = sampler.update(parse(&text).unwrap());
    assert_eq!(stats.cpu_percent, Some(0.0));
    assert_eq!(stats.networks[0].receive_bps, Some(0));
    assert_eq!(stats.networks[1].receive_bps, None);
}

#[test]
fn memory_falls_back_for_old_kernels_and_clamps_available_memory() {
    let text = fixture(1.0, 1, 9, 0, 0, true);
    let fallback = text.replace(
        "MemAvailable: 400 kB",
        "MemFree: 100 kB\nBuffers: 50 kB\nCached: 200 kB\nSReclaimable: 40 kB\nShmem: 20 kB",
    );
    assert_eq!(parse(&fallback).unwrap().memory.unwrap().used, 630 * 1024);
    assert_eq!(
        parse(&text.replace("MemAvailable: 400 kB", "MemAvailable: 2000 kB"))
            .unwrap()
            .memory
            .unwrap()
            .used,
        0
    );
    assert!(parse(&text.replace("MemTotal: 1000 kB", "MemTotal: 0 kB"))
        .unwrap()
        .memory
        .is_none());
}

#[test]
fn malformed_or_unsupported_samples_are_not_successful_zero_readings() {
    assert!(matches!(
        parse("__XSFTP_UNSUPPORTED__\n"),
        Err(Error::MonitorUnsupported)
    ));
    let text = fixture(10.0, 100, 900, 0, 0, true);
    for bad in [
        text.replace("__END__", ""),
        text.replace("10 0.0", "NaN 0.0"),
        text.replace("cpu 100", "cpu invalid"),
    ] {
        assert!(parse(&bad).is_err());
    }
    let stats = parse(&text.replace("48%", "NaN%")).unwrap();
    assert_eq!(stats.disks.unwrap().len(), 1);
}

#[test]
fn full_refresh_can_clear_disks_and_cpu_hotplug_needs_a_new_baseline() {
    let mut sampler = Sampler::default();
    sampler.update(parse(&fixture(10.0, 100, 900, 10_000, 20_000, true)).unwrap());
    let mut sample = parse(&fixture(12.0, 200, 1000, 14_000, 26_000, false)).unwrap();
    sample.cores = 3;
    sample.disks = Some(Vec::new());
    let next = sampler.update(sample);
    assert!(next.disks.is_empty());
    assert_eq!(next.cpu_percent, None);
    assert_eq!(next.networks[0].receive_bps, Some(2000));
}

#[cfg(target_os = "linux")]
#[test]
fn actual_collection_script_runs_without_installing_server_tools() {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(command(true))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sample = parse(std::str::from_utf8(&output.stdout).unwrap()).unwrap();
    assert!(sample.cores > 0);
    assert!(sample.memory.unwrap().total > 0);
    assert!(sample.system.is_some());
    assert!(sample.disks.is_some());
}
