# xsftp-sftp

The application's SFTP client and adaptive file-transfer scheduler, directly
depending on `russh-sftp`. `xsftp-core` routes all SFTP file I/O through this
crate; it has no separate high-level `russh-sftp` transfer implementation.

The crate takes an existing `AsyncRead + AsyncWrite` transport. SSH authentication,
encryption, connections, application tasks, credentials, and UI stay outside it.
`russh` is only a development dependency for the real-server experiment.

## Scope

- One remote handle per reader/writer; explicit-offset raw READ/WRITE requests.
- Adaptive windows by default: initial 16, minimum 4, maximum 128 requests.
  `Window::Fixed` remains available for experiments and callers needing a fixed
  limit. Downloads and uploads use the same minimal controller.
- Fixed 64 KiB framed data packets, with payload reduced for protocol overhead,
  the file handle where applicable, and negotiated server limits. Peers without
  a limits extension use at most 32 KiB payloads.
- An 8 MiB default budget per reader/writer for unconsumed read data or
  unconfirmed write span, including staged writes and out-of-order confirmations.
- Ordered read-ahead, retries for successful short reads, source-size checks,
  and coalescing small input chunks into full write packets.
- Request completion latency, window changes, throughput, and confirmation
  progress exposed to the caller. The latency includes library/SSH buffering,
  transport, and server processing; it is not a pure network RTT measurement.
- Exclusive creation, overwrite, partial I/O, cancellation, connection errors,
  and explicit resume checkpoints. Writer checkpoints count confirmed data.
- Metadata, directory listing, and rename operations on the same SFTP client.

Application coverage includes local uploads/downloads, server-to-server streams
through this machine, mixed-protocol disk-cache transfers on their SFTP side,
directory task children, opening files, and editor reads/saves. Same-server
copies also use adaptive streaming. Same-server moves first try SFTP RENAME,
which transfers no file data, then fall back to adaptive streaming if needed.
There is no adaptive packet-size controller, history database, algorithm plugin
framework, or automatic retry policy.

## Feedback controller

The controller keeps the framed packet size fixed and adjusts the byte target
`W = request_limit × effective_payload`. The initial request limit is 16, with
bounds 4–128; the configured memory budget can lower these bounds further.
`W` limits live WRITE bytes and the unconsumed READ span. Writes may additionally
stage one packet, and a smaller new target drains existing requests rather than
cancelling them. The independent 8 MiB hard span budget always applies.

Each request records completion in its own task, before the caller collects its
result. Completed JoinSet entries are not live requests. Successful byte counts
are independent of the contiguous resume checkpoint. An aborted request releases
its live count and reserved bytes without reporting success.

Learning requires sustained caller demand and a genuinely full request window.
Source pauses, slow consumers, and memory stalls behind an out-of-order hole do
not justify growing the window. Dropping a caller future ends its demand period.
A first completion establishes the sampling clock after startup or a resize;
old-setting requests drain before new-setting measurements are used.

A measurement requires at least eight successful replies, one window of bytes,
and at least the mean completion latency or 200 ms, whichever is longer. Two
adjacent measurements form a comparison; pairs with more than 15% relative
variation are discarded. Changes completed while the caller is idle are deferred
until it resumes. Invalid demand/fullness samples abandon unverified probes but
retain the stable reference and learned exploration state. Long pauses discard
old references and unverified probes.

Startup probes double the target. An increase is retained only when measured
throughput improves beyond both 5% and the estimated noise margin. After a
failed increase and a bounded cooldown, probes alternate with reductions; normal increases use
quarter-window steps. Reductions use roughly
one-quarter steps and must preserve at least 95% of the stable phase's measured
peak. A shrink with a clearly harmful first valid measurement can roll back
early; accepting changes still requires a full measurement pair. Rejected
changes in either direction restore and remeasure the previous setting, with
bounded probe backoff. An unmeasurable startup probe does not incur a failure
cooldown. Significant throughput changes refresh the reference and can
restart fast exploration. There is no lifetime-minimum latency baseline.

These are experimental application-level heuristics, not a reproduction of a
TCP congestion controller or a guarantee of optimal throughput. Packet-size
adaptation remains deferred. See [ADAPTIVE_FEEDBACK.md](ADAPTIVE_FEEDBACK.md) for
before/after results, limitations, and reproduction commands.
The subsequent [throughput regression investigation](THROUGHPUT_REGRESSION.md)
separates startup/downward-probe costs, SSH receive-credit limits and CPU/lock
overhead using fixed-window and actuator interventions.
The [targeted feedback refinement](ADAPTIVE_REFINEMENT.md) implements the sample
invalidation and probe-cost fixes, with short/long transfers and path/caller
transition validation.

## Correctness contract

`Progress::acknowledged` advances only over contiguous successful WRITE replies.
A WRITE acknowledgement is server acceptance, not an `fsync` durability promise.
The report is successful only after all writes are acknowledged, remote size is
checked, and CLOSE succeeds.

`Destination::CreateNew` refuses an existing destination. For
`Destination::Resume(offset)`, the caller must verify source identity, position
the input at `offset`, and prepare a remote file whose length equals `offset`.
The streaming `WriteMode::Resume { offset, discard_tail: true }` validates that
the file is at least `offset` bytes long and truncates an uncertain tail before
writing. The application uses this mode with its persisted confirmed checkpoint.
Unconfirmed writes may already have reached the server or remain in transport
buffers. Failed or dropped transfers immediately retire their dedicated SFTP
channel and interrupt protocol I/O; retired channels never re-enter the idle
pool. The caller must still verify source identity and ensure the old transport
has stopped before preparing a destination for resume.

Reader output is ordered and bounded, and cancelled `read_chunk` futures do not
skip data. Unexpected EOF and a changed source size fail the transfer. Size
checks cannot detect a same-size external edit. Metadata and authentication
policies stay with the application.

The byte budget bounds submitted data beyond the confirmation frontier. It is
not an exact RSS limit: packet serialization, request bookkeeping, the source,
SSH, and kernel buffers have their own memory costs.

## Reproduce

From the workspace root, using the configured development container if needed:

```sh
cargo test -p xsftp-sftp --locked
cargo clippy -p xsftp-sftp --all-targets --locked -- -D warnings
cargo run -p xsftp-sftp --example simulate --locked > simulation.jsonl
cargo build -p xsftp-sftp --example upload_bench --release --locked
```

`simulate` uses a protocol peer with a serialized byte service and delayed
replies, plus Tokio's virtual clock. It compares fixed windows 4, 8, 16, 32, 64,
128 and adaptive 16→4…128 under four controlled cases. This isolates the mechanism;
its reported virtual throughput does not measure TCP, SSH, CPU, or disk speed.

For a real server, set `XSFTP_BENCH_PASSWORD` and `XSFTP_BENCH_HOST_KEY` in the
environment. The latter must be the verified `SHA256:...` host-key fingerprint.
Run:

```sh
XSFTP_BENCH_MIB=1 XSFTP_BENCH_ROUNDS=1 \
  XSFTP_BENCH_MODES=upstream16,16,64,adaptive \
  target/release/examples/upload_bench HOST USER > results.jsonl
```

Optional `XSFTP_BENCH_MODES` selects a comma-separated subset of
`upstream16,4,8,16,32,64,128,adaptive`. Upstream16 reproduces the application's
previous high-level writer configuration as a benchmark baseline. Custom modes
use the shared adaptive crate's raw-request scheduler.
Both include OPEN, acknowledged writes, remote-size verification, and CLOSE in
their elapsed transfer time. SSH/SFTP setup and SHA-256 verification are excluded.
Both implementations configure a 64 KiB framed WRITE limit. The new report's
`block_bytes` is the effective payload after subtracting header and handle bytes.

The benchmark creates a private directory with remote `mktemp`, creates exclusive
files, checks their remote SHA-256 against the local payload, and removes each
file and the directory after use. Verification/cleanup use a separate SSH control
connection; each upload gets a fresh data connection. Modes rotate order between
rounds. Keep hosts sequential when they share a network bottleneck. Interrupted
experiments print their directory on stderr for targeted cleanup.

Use files larger than `window × effective_block_size` to exercise a full request
window. A 1 MiB test cannot compare a full 64-request window against 16 at 64 KiB;
it is primarily a correctness and short-transfer test. Larger repeated uploads
are needed to assess convergence and sustained throughput. Start with 4 MiB for
the 64-request comparison; use larger repeated runs on a sufficiently stable
link. Requests have a 120-second timeout and each trial has a 180-second time
budget, so very slow links may exceed the budget without a protocol error.

The application-level manual check exercises the real task queue, uploads,
downloads, cross-server relays, same-server copies/moves, editor save/read,
range I/O, directory children, and empty files. It uses encrypted temporary
credentials and a private scratch directory on each server, then removes them:

```sh
export XSFTP_INTEGRATION_PASSWORD=...  # test-server password
cargo run -p xsftp-core --example sftp_integration --locked -- \
  HOST_A=SHA256:... HOST_B=SHA256:... HOST_C=SHA256:...
```

Each downloaded result is compared byte for byte with its source. These small
files validate integration, not adaptive convergence or sustained throughput.
See [EXPERIMENTS.md](EXPERIMENTS.md) for historical performance observations and
[INTEGRATION.md](INTEGRATION.md) for the application integration checks.
The historical equal-inflight request-count/payload-size study is in
[PARAMETER_REDUCTION.md](PARAMETER_REDUCTION.md). Its manual experiments do not
change the application's packet-size default. The feedback revision above was implemented afterward.

## References

- [TCP Vegas, SIGCOMM 1994](https://doi.org/10.1145/190314.190317): delay-based queue estimation.
- [Netflix concurrency-limits](https://github.com/Netflix/concurrency-limits): application-level concurrency control and Gradient2.
- [BBR, ACM Queue 2016](https://research.google/pubs/bbr-congestion-based-congestion-control-2/): bandwidth/latency modeling; not implemented here.
- [HARP, SC 2016](https://cse.buffalo.edu/faculty/tkosar/papers/sc_2016.pdf): application-level parameter experiments.
- [OpenSSH protocol extensions](https://github.com/openssh/openssh-portable/blob/master/PROTOCOL): negotiated request limits.
