//! Isolate the real controller's CPU path; excludes SFTP, SSH and task spawning.
#[allow(dead_code)]
#[path = "../src/control.rs"]
mod control;

use std::collections::VecDeque;
use std::hint::black_box;
use std::time::Instant;

use serde_json::json;
use xsftp_sftp::Window;

fn measure(mode: Window, requests: usize) -> f64 {
    let flow = control::Controller::new(mode, 65536, 8 * 1024 * 1024);
    let mut pending: VecDeque<_> = (0..32).map(|_| flow.request(65536)).collect();
    let started = Instant::now();
    let demand = flow.demand();
    flow.waiting(true);
    for _ in 0..requests {
        black_box(pending.pop_front().unwrap().success(65536));
        flow.waiting(false);
        pending.push_back(flow.request(65536));
        flow.waiting(true);
    }
    drop(demand);
    let nanos = started.elapsed().as_nanos() as f64 / requests as f64;
    flow.stop();
    drop(pending);
    black_box(flow.completed());
    nanos
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let requests = 1_000_000;
    for round in 0..6 {
        let modes = if round % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        };
        for adaptive in modes {
            let mode = if adaptive {
                Window::Adaptive {
                    initial: 32,
                    min: 32,
                    max: 32,
                }
            } else {
                Window::Fixed(32)
            };
            println!(
                "{}",
                json!({"round":round,"adaptive_pinned":adaptive,"requests":requests,"ns_per_request":measure(mode,requests),"scope":"send, completion, waiting transitions; one producer, no lock contention or I/O"})
            );
        }
    }
}
