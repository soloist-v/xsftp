# Upload mechanism experiments — 2026-10-28

Historical prototype snapshot, before application integration. At the time of
these measurements the application retained its old uploader and this crate's
adaptive controller was opt-in. The subsequent user-requested integration now
uses adaptive readers/writers throughout the application; see
[INTEGRATION.md](INTEGRATION.md). The measurements below are preserved unchanged
and do not establish a general performance improvement for the integrated code.
The later controller revision is documented in
[ADAPTIVE_FEEDBACK.md](ADAPTIVE_FEEDBACK.md).

The first question is whether the request window is limiting throughput, rather
than whether several published controllers can be combined. Packet payload size
stays fixed during each transfer. Compare fixed windows first, then one minimal
delay-based controller using exactly the same request scheduler.

## Controlled mechanism experiment

Run `cargo run -p xsftp-sftp --example simulate --locked`. The input is 16 MiB of
deterministic pseudorandom bytes. Every output is checked byte for byte. The peer
serializes byte service at a known rate and delays acknowledgements. Tokio's
virtual clock makes these mechanism comparisons repeatable. These are modeled
rates, not measured network/disk throughput.

All configured fixed windows 4, 8, 16, 32, 64, 128, plus adaptive 16→4…128, were
tested. The table selects the principal comparisons; raw results retain all 28
cases. Each cell is **modeled MiB/s / acknowledgement p95 ms**.

| Case | Fixed 16 | Fixed 64 | Adaptive | Final adaptive window |
|---|---:|---:|---:|---:|
| 5 ms latency, 32 MiB/s service | 31.62 / 32 | 31.62 / 125 | 31.62 / 32 | 9 |
| 100 ms latency, 32 MiB/s service | 9.15 / 108 | 26.62 / 202 | 16.28 / 134 | 34 |
| 100 ms latency, 4 MiB/s service | 3.90 / 250 | 3.90 / 1000 | 3.90 / 250 | 10 |
| 100 ms latency, service falls 32→4 MiB/s halfway through | 5.49 / 250 | 6.84 / 1000 | 6.15 / 516 | 9 |

What this establishes:

1. A small request window can limit throughput when latency is large relative to
   service time. Increasing it can materially improve that specific bottleneck.
2. Once byte service is saturated, larger windows can add acknowledgement delay
   without increasing throughput.
3. The prototype can grow under a backlog and back off after a capacity drop.
   It does not consistently reach the best fixed-window throughput. In the
   high-latency case it remains substantially slower than fixed 64. Startup
   transients and convergence cost are part of total file-transfer time.

This model does not include TCP congestion control/retransmissions, SSH framing
or encryption, CPU saturation, disk persistence, or competing real traffic.
Its results validate a mechanism, not a general performance claim.

## Real-server method

The three user-provided Ubuntu servers are tested sequentially. Each trial has
a fresh SSH data connection and a new SFTP channel. A separate SSH control
connection performs SHA-256 verification and cleanup. Host keys are pinned to
the fingerprints observed during the initial connection check; credentials are
provided only through the benchmark process environment.

The initial 4 MiB preflight exposed request timeouts with a 30-second timeout.
A separate Paramiko upload of approximately 4 MiB completed in 54.53 seconds.
Subsequent trials use the application's 120-second request timeout and a
180-second whole-trial cap. The failed preflight is retained as a failure
observation and is excluded from throughput summaries.

Five ICMP probes per server observed approximately 98–362 ms latency, with
similar spikes across all three hosts. This is a small observation sample and
does not characterize a long-term packet-loss rate or isolate the bottleneck.

A TCP snapshot of the active upload to server 100 showed `bytes_sent=1472796`,
`bytes_retrans=535616`, `cwnd=8`, `mss=1343`, and `notsent=115030`. The congestion
window at that instant was approximately 10.5 KiB and the sender had queued data.
These are cumulative retransmitted bytes, **not a packet-loss percentage**.
The snapshot shows the application was not starving that TCP connection at that
instant; a larger SFTP window cannot directly raise its congestion window.
This is evidence to investigate transport behavior before adding application
control complexity, rather than proof of a permanent bottleneck for every run.

The initial controlled real-server matrix uses a **1 MiB file, two rounds**, and
four modes: upstream high-level 16, new fixed 16, new fixed 64, and adaptive.
The payload's SHA-256 is checked remotely after every successful upload. Mode
order rotates between rounds; uploaded files and private temporary directories
are removed after use.

A 1 MiB file has only sixteen 64 KiB payloads. Consequently this matrix verifies
correctness and measures short-transfer behavior; it cannot exercise a full
64-request window or establish sustained adaptive throughput. In particular,
timing differences between these short trials must not be attributed to window
adaptation. The first server alone showed several-fold timing variation.

The initial short-test executable requested 64 KiB payloads in custom modes;
the upstream setting denoted 64 KiB framed packets. Those archived results are
short-transfer validation only. The final implementation uses framed packet
sizes consistently, subtracts the exact header/handle size, and tests the actual
wire-frame bound. The first executable could also report a terminal window
update after all input was submitted; a regression test now suppresses that
redundant decision. Neither observation justifies a throughput claim.

All 24 short trials completed and passed remote SHA-256 verification. The table
shows the observed **seconds per 1 MiB file** across two rounds; it is not a
ranking of controller quality:

| Server | Upstream 16 | New fixed 16 | New fixed 64 | Adaptive |
|---|---:|---:|---:|---:|
| 97 | 9.27–15.00 | 11.93–21.17 | 6.30–14.02 | 48.36–58.98 |
| 99 | 27.44–44.60 | 87.32–97.56 | 53.78–56.37 | 39.99–45.07 |
| 100 | 54.26–101.86 | 76.86–84.87 | 67.34–68.58 | 22.60–78.88 |

Raw short-transfer records and the executable fingerprint are archived in
[`experiments/2026-10-28/`](experiments/2026-10-28/). The short tests alone give no
basis for enabling adaptation in production.

## Matched-packet 4 MiB comparison

A subsequent run on server 97 uses the final implementation, identical 64 KiB
framed WRITE limits in both implementations, and a 4 MiB file. The custom
scheduler negotiated a 65,507-byte payload and issued 65 writes. This is large
enough to fill a 64-request window. Each mode was run once, sequentially, over a
fresh data connection. These results exercise the mechanism but are not a
statistically controlled throughput comparison.

| Mode | Transfer seconds | MiB/s | ACK p95 seconds | Peak requests | SHA-256 |
|---|---:|---:|---:|---:|---|
| Upstream fixed 16 | 40.89 | 0.098 | not exposed | 16 configured | pass |
| New fixed 16 | whole-trial cap at 180 s | — | — | — | incomplete; partial file removed |
| New fixed 64 | 94.96 | 0.042 | 87.33 | 64 | pass |
| Adaptive | 22.60 | 0.177 | 8.83 | 16 | pass |

The adaptive run changed its window **16→12 at 9.38 s, then 12→9 at 16.95 s**,
while there was still data to submit. This demonstrates working adaptation over
a real SSH/SFTP connection. Its favorable elapsed time in this single run does
not establish a reliable speedup: a fixed-16 run hit the time budget, fixed 64
was slower than upstream 16, and TCP state varied substantially between runs.

During the new fixed-16 run, another TCP snapshot showed `cwnd=7`, `mss=1368`,
`notsent=403448`, and `bytes_retrans=986380`. Again, the TCP sender had data
available and substantial retransmission. This supports investigating the link
and transport before assuming that increasing SFTP concurrency is the key fix.

Across the formal real-server tests, **27 of 28 trials passed SHA-256 verification;
one reached the explicit 180-second whole-trial budget**. That budget expiry is
not reported as a hash failure. All five private benchmark directories,
including the aborted preflight, were checked for removal after the experiments.
The raw records, executable fingerprints, TCP snapshots, and cleanup audit are
in the archived experiment directory.

## Implementation checks

The regression suite covers actual SFTP packet exchange with the controlled peer:

- overlapping writes, exact final content, and monotonic contiguous confirmation;
- delayed/out-of-order acknowledgements and bounded unconfirmed span;
- server write rejection, connection loss, and request timeout;
- cancellation, dropping the upload future, and reconnect/prepared-tail resume;
- rejecting mismatched resume lengths and existing destinations;
- negotiated write limits and conservative handling of missing extensions;
- empty input, invalid options, and cancellation before creating a file;
- bounded adaptive growth, backoff after a capacity drop, and no tuning after EOF.

The new crate is also checked with `cargo clippy -p xsftp-sftp --all-targets
--locked -- -D warnings` and a Windows MSVC release build. Application regression
tests continue to run as part of the workspace suite. The final workspace run
passed **263 tests**, including **16 new upload tests**; three existing tests
were ignored.

## Prototype decision, before the subsequent integration request

Keep the new crate independently measurable and retain fixed-window behavior as
its default. The current evidence does not justify replacing the application's
uploader or enabling adaptation by default.

The next performance question is whether a stable, longer real transfer benefits
from a larger request window after controlling for TCP state and link variation.
A smaller fixed-window baseline is also appropriate when TCP already has queued
data and a congestion window much smaller than one SFTP request. Any additional
mechanism should answer an observed issue in that experiment. Packet size
adaptation, history learning, and extra controllers remain deferred.

Cancelling retires the protocol session, but submitted writes can already be in
SSH/server buffers. Before truncating and resuming a path, the caller must ensure
the old data transport has stopped and verify source identity. This experiment
does not claim WRITE acknowledgements provide power-loss durability.
