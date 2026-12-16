# Vendored ConPTY adapter

This is the MIT-licensed `conpty` 0.7.0 adapter from
[`soloist-v/Dolores-rs`](https://github.com/soloist-v/Dolores-rs),
`crates/pfs/crates/conpty`, copied from checkout
`a3337520816c7b9fc24c671098fcc71aa2c54b65`.
The original library is [`zhiburt/conpty`](https://github.com/zhiburt/conpty).
The original authorship and license are preserved in `Cargo.toml` and `LICENSE`.

The pfs adapter uses `windows` 0.62, inherits the command's environment, and
transfers pipe ownership to `std::fs::File` without closing its handle. XSFTP
wraps those files in `tokio::fs::File`, as pfs does. Tokio schedules these
synchronous pipe operations on its blocking pool; this is not an IOCP backend.

Local changes:

- Omit examples and the unused example/test dependency.
- Own the process attribute allocation with its original size and alignment.
- Release handles when console creation or process launch fails.
- Close the adapter's pipe handles before closing ConPTY. The caller drains its
  duplicate output handle concurrently with console shutdown, as required by
  [ClosePseudoConsole](https://learn.microsoft.com/en-us/windows/console/closepseudoconsole).

The Windows-only library is excluded from the Linux workspace's test members.
Windows terminal integration tests are in
`crates/xsftp-core/tests/local_terminal_windows.rs` and run with:

```powershell
cargo test --locked --release -p xsftp-core --test local_terminal_windows
```
