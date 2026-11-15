//! Byte-window feedback shared by readers/writers. Request tasks measure actual
//! completions; collecting a finished JoinSet entry is not a new acknowledgement.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::time::Instant;

use crate::Window;

const MIN_EPOCH: Duration = Duration::from_millis(200);
const RATE_MARGIN: f64 = 0.05;
const MAX_NOISE: f64 = 0.15;
const RATE_DRIFT: f64 = 0.20;

#[derive(Clone)]
pub(crate) struct Controller(Arc<Shared>);

struct Shared {
    adaptive: bool,
    limit: AtomicUsize,
    budget: AtomicUsize,
    pending: AtomicUsize,
    pending_bytes: AtomicU64,
    completed: AtomicU64,
    peak: AtomicUsize,
    changes: AtomicUsize,
    inner: Mutex<Feedback>,
}

/// Dropping/cancelling a caller future must end its demand interval.
pub(crate) struct Demand(Option<Controller>);

impl Drop for Demand {
    fn drop(&mut self) {
        if let Some(flow) = &self.0 {
            flow.activity(false);
        }
    }
}

/// One live request. Error/abort releases accounting without reporting success.
pub(crate) struct Request {
    flow: Controller,
    sent: Instant,
    bytes: usize,
    generation: u64,
    finished: bool,
}

impl Request {
    pub(crate) fn success(mut self, bytes: usize) -> Duration {
        let now = Instant::now();
        self.flow.finish(&self, Some(bytes), now);
        self.finished = true;
        now - self.sent
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if !self.finished {
            self.flow.finish(self, None, Instant::now());
        }
    }
}

impl Controller {
    pub(crate) fn new(mode: Window, block: usize, memory: usize) -> Self {
        let (adaptive, initial, min, max) = match mode {
            Window::Fixed(n) => (false, n, n, n),
            Window::Adaptive { initial, min, max } => {
                let max = max.min((memory / block).max(1));
                (true, initial.min(max), min.min(max), max)
            }
        };
        let budget = if adaptive { initial * block } else { memory };
        Self(Arc::new(Shared {
            adaptive,
            limit: AtomicUsize::new(initial),
            budget: AtomicUsize::new(budget),
            pending: AtomicUsize::new(0),
            pending_bytes: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            peak: AtomicUsize::new(0),
            changes: AtomicUsize::new(0),
            inner: Mutex::new(Feedback::new(block, min, max, initial)),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Feedback> {
        self.0.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn limit(&self) -> usize {
        self.0.limit.load(Ordering::Acquire)
    }
    pub(crate) fn budget(&self) -> usize {
        self.0.budget.load(Ordering::Acquire)
    }
    pub(crate) fn pending(&self) -> usize {
        self.0.pending.load(Ordering::Acquire)
    }
    pub(crate) fn pending_bytes(&self) -> u64 {
        self.0.pending_bytes.load(Ordering::Acquire)
    }
    pub(crate) fn completed(&self) -> u64 {
        self.0.completed.load(Ordering::Acquire)
    }
    pub(crate) fn peak(&self) -> usize {
        self.0.peak.load(Ordering::Acquire)
    }
    pub(crate) fn changes(&self) -> usize {
        self.0.changes.load(Ordering::Acquire)
    }

    pub(crate) fn demand(&self) -> Demand {
        if !self.0.adaptive {
            return Demand(None);
        }
        self.activity(true);
        Demand(Some(self.clone()))
    }

    fn activity(&self, active: bool) {
        let mut state = self.lock();
        let now = Instant::now();
        state.tick(now);
        if !state.enabled {
            return;
        }
        if active && !state.demand {
            let idle = now - state.idle_since;
            let horizon = state
                .reference
                .map(|r| r.sample.latency * 2)
                .unwrap_or(MIN_EPOCH)
                .max(Duration::from_millis(500));
            if idle >= horizon {
                if let Some(trial) = state.trial.take() {
                    state.resize(trial.from.limit, now, &self.0);
                }
                state.reference = None;
                state.pair = None;
                state.deferred = None;
                state.peak_rate = 0.0;
                state.fast = true;
                state.next = Direction::Up;
                state.hold = 0;
                state.backoff = 2;
                state.warmed = false;
                state.epoch = Epoch::new(now);
            }
        }
        state.demand = active;
        if active {
            if let Some(sample) = state.deferred.take() {
                state.apply(sample, now, &self.0);
            }
        }
        if !active {
            state.waiting = false;
            state.idle_since = now;
        }
    }

    pub(crate) fn waiting(&self, waiting: bool) {
        if self.0.adaptive {
            let mut state = self.lock();
            state.tick(Instant::now());
            state.waiting = waiting;
        }
    }

    pub(crate) fn stop(&self) {
        if self.0.adaptive {
            let mut state = self.lock();
            state.enabled = false;
            state.demand = false;
            state.waiting = false;
            state.deferred = None;
        }
    }

    pub(crate) fn request(&self, bytes: usize) -> Request {
        let sent = Instant::now();
        let (generation, count) = if self.0.adaptive {
            let mut state = self.lock();
            state.tick(Instant::now());
            state.pending += 1;
            self.0.pending.store(state.pending, Ordering::Release);
            (state.generation, state.pending)
        } else {
            (0, self.0.pending.fetch_add(1, Ordering::AcqRel) + 1)
        };
        self.0
            .pending_bytes
            .fetch_add(bytes as u64, Ordering::AcqRel);
        self.0.peak.fetch_max(count, Ordering::Relaxed);
        Request {
            flow: self.clone(),
            sent,
            bytes,
            generation,
            finished: false,
        }
    }

    fn finish(&self, request: &Request, bytes: Option<usize>, now: Instant) {
        self.0
            .pending_bytes
            .fetch_sub(request.bytes as u64, Ordering::AcqRel);
        if let Some(bytes) = bytes {
            self.0.completed.fetch_add(bytes as u64, Ordering::AcqRel);
        }
        if !self.0.adaptive {
            self.0.pending.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        let mut state = self.lock();
        let at = Instant::now();
        state.tick(at);
        state.pending -= 1;
        self.0.pending.store(state.pending, Ordering::Release);
        if request.generation != state.generation {
            state.settling = state.settling.saturating_sub(1);
            if state.settling == 0 {
                state.epoch = Epoch::new(at);
            }
        } else if state.enabled && state.settling == 0 {
            if let Some(bytes) = bytes {
                state.ack(bytes, request.sent, now, at, &self.0);
            }
        }
        if bytes.is_none() {
            state.enabled = false;
        }
    }
}

#[derive(Clone, Copy)]
struct Measurement {
    rate: f64,
    latency: Duration,
    noise: f64,
}

impl Measurement {
    fn pair(self, other: Self) -> Self {
        Self {
            rate: (self.rate + other.rate) / 2.0,
            latency: (self.latency + other.latency) / 2,
            noise: (self.rate - other.rate).abs() / (self.rate + other.rate).max(1.0),
        }
    }
}

#[derive(Clone, Copy)]
struct Reference {
    limit: usize,
    sample: Measurement,
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Up,
    Down,
}

struct Trial {
    from: Reference,
    direction: Direction,
}

struct Epoch {
    start: Instant,
    last: Instant,
    demand: Duration,
    full: Duration,
    samples: usize,
    bytes: u64,
    latency: Duration,
    first_send: Option<Instant>,
    last_send: Option<Instant>,
}

impl Epoch {
    fn new(now: Instant) -> Self {
        Self {
            start: now,
            last: now,
            demand: Duration::ZERO,
            full: Duration::ZERO,
            samples: 0,
            bytes: 0,
            latency: Duration::ZERO,
            first_send: None,
            last_send: None,
        }
    }
}

struct Feedback {
    block: usize,
    min: usize,
    max: usize,
    limit: usize,
    pending: usize,
    generation: u64,
    settling: usize,
    enabled: bool,
    demand: bool,
    waiting: bool,
    warmed: bool,
    idle_since: Instant,
    epoch: Epoch,
    pair: Option<Measurement>,
    deferred: Option<Measurement>,
    reference: Option<Reference>,
    trial: Option<Trial>,
    peak_rate: f64,
    fast: bool,
    next: Direction,
    hold: usize,
    backoff: usize,
}

impl Feedback {
    fn new(block: usize, min: usize, max: usize, limit: usize) -> Self {
        let now = Instant::now();
        Self {
            block,
            min,
            max,
            limit,
            pending: 0,
            generation: 0,
            settling: 0,
            enabled: true,
            demand: false,
            waiting: false,
            warmed: false,
            idle_since: now,
            epoch: Epoch::new(now),
            pair: None,
            deferred: None,
            reference: None,
            trial: None,
            peak_rate: 0.0,
            fast: true,
            next: Direction::Up,
            hold: 0,
            backoff: 2,
        }
    }

    fn tick(&mut self, now: Instant) {
        let elapsed = now - self.epoch.last;
        if self.demand {
            self.epoch.demand += elapsed;
            if self.waiting && self.pending >= self.limit {
                self.epoch.full += elapsed;
            }
        }
        self.epoch.last = now;
    }

    fn resize(&mut self, limit: usize, now: Instant, shared: &Shared) {
        let limit = limit.clamp(self.min, self.max);
        if limit == self.limit {
            return;
        }
        self.limit = limit;
        self.generation += 1;
        self.settling = self.pending;
        self.warmed = false;
        self.epoch = Epoch::new(now);
        self.pair = None;
        shared
            .budget
            .store(self.limit * self.block, Ordering::Release);
        shared.limit.store(self.limit, Ordering::Release);
        shared.changes.fetch_add(1, Ordering::Relaxed);
    }

    fn ack(
        &mut self,
        bytes: usize,
        sent: Instant,
        completed: Instant,
        now: Instant,
        shared: &Shared,
    ) {
        // Establish a completion-clock origin after filling the new pipeline.
        // Charging its initial latency to throughput biases the first pair.
        if !self.warmed {
            self.warmed = true;
            self.epoch = Epoch::new(now);
            return;
        }
        self.epoch.samples += 1;
        self.epoch.bytes += bytes as u64;
        self.epoch.latency += completed - sent;
        self.epoch.first_send = Some(self.epoch.first_send.map_or(sent, |s| s.min(sent)));
        self.epoch.last_send = Some(self.epoch.last_send.map_or(sent, |s| s.max(sent)));
        let elapsed = now - self.epoch.start;
        let latency = self.epoch.latency.div_f64(self.epoch.samples as f64);
        if self.epoch.samples < 8
            || self.epoch.bytes < (self.limit * self.block) as u64
            || elapsed < MIN_EPOCH.max(latency)
        {
            return;
        }
        let valid = self.epoch.demand.as_secs_f64() >= elapsed.as_secs_f64() * 0.75
            && self.epoch.full.as_secs_f64() >= elapsed.as_secs_f64() * 0.5;
        let send_span = self.epoch.last_send.unwrap() - self.epoch.first_send.unwrap();
        let sample = Measurement {
            rate: self.epoch.bytes as f64 / elapsed.max(send_span).as_secs_f64(),
            latency,
            noise: 0.0,
        };
        self.epoch = Epoch::new(now);
        if !valid {
            self.pair = None;
            self.deferred = None;
            // Missing demand/fullness invalidates this measurement, not the
            // path. Abandon an unverified probe without forgetting the stable
            // setting or restarting fast growth on the next caller operation.
            self.abandon_probe(now, shared);
            return;
        }
        // A clearly harmful shrink need not consume a second measurement
        // epoch. Only valid, well-supplied traffic can trigger this shortcut;
        // ordinary acceptance still requires the full measurement pair.
        if self.pair.is_none()
            && self.trial.as_ref().is_some_and(|trial| {
                trial.direction == Direction::Down
                    && sample.rate
                        < trial.from.sample.rate
                            * (1.0 - RATE_DRIFT.max(2.0 * trial.from.sample.noise))
            })
        {
            let trial = self.trial.take().unwrap();
            self.reject_probe(trial, now, shared);
            return;
        }
        let Some(previous) = self.pair.take() else {
            self.pair = Some(sample);
            return;
        };
        let sample = previous.pair(sample);
        if !self.demand {
            self.deferred = Some(sample);
            return;
        }
        self.apply(sample, now, shared);
    }

    fn apply(&mut self, sample: Measurement, now: Instant, shared: &Shared) {
        if sample.noise > MAX_NOISE {
            self.abandon_probe(now, shared);
            if self.reference.is_some() {
                self.hold = self.backoff;
            }
            return;
        }
        self.evaluate(sample, now, shared);
    }

    fn abandon_probe(&mut self, now: Instant, shared: &Shared) {
        if let Some(trial) = self.trial.take() {
            self.resize(trial.from.limit, now, shared);
            self.reference = Some(trial.from);
            // An unmeasurable startup probe has not disproved growth. Keep
            // startup responsive after a brief caller pause, while a settled
            // controller retains its cooldown and smaller exploration step.
            if !self.fast {
                self.hold = self.backoff;
            }
        }
    }

    fn reject_probe(&mut self, trial: Trial, now: Instant, shared: &Shared) {
        self.resize(trial.from.limit, now, shared);
        self.reference = Some(trial.from);
        self.fast = false;
        self.next = if trial.direction == Direction::Up {
            Direction::Down
        } else {
            Direction::Up
        };
        // Both directions pay for failed probes. In particular, a failed
        // increase is not followed immediately by a throughput-losing shrink.
        // Fresh evidence of a changed path can bypass this bounded cooldown.
        self.hold = self.backoff;
        // Only a losing shrink increases the penalty. An unhelpful increase
        // does not establish that the smaller stable window is harmful; making
        // it also double the penalty unnecessarily delays later recovery.
        if trial.direction == Direction::Down {
            self.backoff = (self.backoff * 2).min(8);
        }
    }

    fn evaluate(&mut self, sample: Measurement, now: Instant, shared: &Shared) {
        if let Some(trial) = self.trial.take() {
            let tolerance = RATE_MARGIN.max(2.0 * sample.noise.max(trial.from.sample.noise));
            let accept = match trial.direction {
                Direction::Up => sample.rate > trial.from.sample.rate * (1.0 + tolerance),
                // Every shrink is compared with one recent peak, avoiding
                // indefinitely compounding a 5% loss at each shrink.
                Direction::Down => sample.rate >= self.peak_rate * (1.0 - RATE_MARGIN),
            };
            if accept {
                self.reference = Some(Reference {
                    limit: self.limit,
                    sample,
                });
                self.peak_rate = self.peak_rate.max(sample.rate);
                let faster = sample.rate > trial.from.sample.rate * (1.0 + tolerance);
                self.fast = trial.direction == Direction::Up || faster;
                self.next = if faster {
                    Direction::Up
                } else {
                    trial.direction
                };
                self.hold = 0;
                self.backoff = 2;
                // The candidate already has a validated measurement pair;
                // it is also the baseline for the next probe.
                self.begin_probe(self.reference.unwrap(), now, shared);
            } else {
                self.reject_probe(trial, now, shared);
            }
            return;
        }
        if let Some(old) = self.reference {
            // Revalidate the unchanged setting: a changed path/server must not
            // be compared with a historical, now unattainable throughput peak.
            let drift = (sample.rate - old.sample.rate).abs() / old.sample.rate.max(1.0);
            let uncertainty = 2.0 * sample.noise.max(old.sample.noise);
            if drift > RATE_DRIFT.max(uncertainty) {
                self.peak_rate = sample.rate;
                // Failures learned on the previous path must not delay useful
                // probes after its throughput reference has been replaced.
                self.backoff = 2;
                self.fast = sample.rate > old.sample.rate;
                self.next = if sample.latency > old.sample.latency.mul_f64(1.2)
                    && sample.rate <= old.sample.rate
                {
                    Direction::Down
                } else {
                    Direction::Up
                };
                self.hold = 0;
            } else if sample.rate > old.sample.rate * (1.0 + RATE_MARGIN.max(uncertainty)) {
                // A confirmed improvement at the unchanged window can end
                // cooldown before the larger phase-change threshold is met.
                // Use the same evidence margin as accepting an upward probe.
                self.fast = true;
                self.next = Direction::Up;
                self.hold = 0;
                self.backoff = 2;
            } else if drift > RATE_MARGIN && drift <= 2.0 * sample.noise {
                // This pair cannot distinguish a changed rate from its own
                // noise. Remeasure the stable window without overwriting its
                // reference; otherwise a recovery spanning pairs is absorbed
                // before it can override cooldown (or starts another shrink).
                return;
            } else if sample.latency > old.sample.latency.mul_f64(1.2)
                && sample.rate <= old.sample.rate * (1.0 + RATE_MARGIN)
            {
                self.next = Direction::Down;
                self.hold = 0;
            }
        }
        let reference = Reference {
            limit: self.limit,
            sample,
        };
        self.reference = Some(reference);
        self.peak_rate = self.peak_rate.max(sample.rate);
        if self.hold > 0 {
            self.hold -= 1;
            return;
        }
        self.begin_probe(reference, now, shared);
    }

    fn begin_probe(&mut self, reference: Reference, now: Instant, shared: &Shared) {
        let direction = if self.next == Direction::Up && self.limit == self.max {
            Direction::Down
        } else if self.next == Direction::Down && self.limit == self.min {
            Direction::Up
        } else {
            self.next
        };
        let next = match direction {
            Direction::Up => {
                if self.fast {
                    self.limit.saturating_mul(2)
                } else {
                    self.limit + self.limit.div_ceil(4)
                }
            }
            Direction::Down => self.limit.saturating_sub(self.limit.div_ceil(4)),
        }
        .clamp(self.min, self.max);
        if next != self.limit {
            self.trial = Some(Trial {
                from: reference,
                direction,
            });
            self.resize(next, now, shared);
        } else {
            self.hold = self.backoff;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 64 * 1024;

    fn measurement(mib: f64) -> Measurement {
        Measurement {
            rate: mib * 1024.0 * 1024.0,
            latency: Duration::from_millis(100),
            noise: 0.0,
        }
    }

    fn stable() -> Controller {
        let controller = Controller::new(
            Window::Adaptive {
                initial: 32,
                min: 4,
                max: 128,
            },
            BLOCK,
            BLOCK * 128,
        );
        let mut state = controller.lock();
        state.reference = Some(Reference {
            limit: 32,
            sample: measurement(20.0),
        });
        state.peak_rate = measurement(20.0).rate;
        state.fast = false;
        state.demand = true;
        drop(state);
        controller
    }

    fn probe(controller: &Controller, direction: Direction) {
        let mut state = controller.lock();
        state.next = direction;
        let reference = state.reference.unwrap();
        state.begin_probe(reference, Instant::now(), &controller.0);
    }

    // Feed the last acknowledgement of a controlled epoch through the real
    // validity/rate path. Earlier replies are represented by its accumulated
    // counters; neither a wall-clock benchmark nor an SSH timing model.
    fn epoch(controller: &Controller, mib: f64, full_fraction: f64) {
        let mut state = controller.lock();
        let samples = ((measurement(mib).rate * 0.25 / BLOCK as f64).ceil() as usize)
            .max(state.limit)
            .max(8);
        let elapsed =
            Duration::from_secs_f64(samples as f64 * BLOCK as f64 / measurement(mib).rate);
        let now = Instant::now();
        state.warmed = true;
        state.epoch = Epoch::new(now - elapsed);
        state.epoch.demand = elapsed;
        state.epoch.full = elapsed.mul_f64(full_fraction);
        state.epoch.samples = samples - 1;
        state.epoch.bytes = ((samples - 1) * BLOCK) as u64;
        state.epoch.latency = measurement(mib).latency * (samples - 1) as u32;
        state.ack(
            BLOCK,
            now - measurement(mib).latency,
            now,
            now,
            &controller.0,
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_invalid_probe_epoch_preserves_the_stable_setting_and_learning() {
        let controller = stable();
        probe(&controller, Direction::Up);
        assert_eq!(controller.limit(), 40);
        // Reproduce the observed 49% full-window epoch without declaring a
        // changed path or turning a settled controller into fast startup.
        epoch(&controller, 20.0, 0.49);
        assert_eq!(controller.limit(), 32);
        controller.activity(false);
        controller.activity(true);
        let state = controller.lock();
        assert_eq!(state.reference.unwrap().limit, 32);
        assert_eq!(state.peak_rate, measurement(20.0).rate);
        assert!(!state.fast);
        assert!(state.trial.is_none());
        assert!(state.hold > 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unmeasurable_startup_probe_does_not_add_a_failure_cooldown() {
        let controller = stable();
        controller.lock().fast = true;
        probe(&controller, Direction::Up);
        assert_eq!(controller.limit(), 64);
        epoch(&controller, 20.0, 0.49);
        assert_eq!(controller.limit(), 32);
        let mut state = controller.lock();
        assert_eq!(state.reference.unwrap().limit, 32);
        assert!(state.fast);
        assert_eq!(state.hold, 0);
        state.apply(measurement(20.0), Instant::now(), &controller.0);
        assert_eq!(state.limit, 64);
    }

    #[tokio::test(start_paused = true)]
    async fn a_clearly_harmful_shrink_rolls_back_after_one_valid_epoch() {
        let controller = stable();
        probe(&controller, Direction::Down);
        assert_eq!(controller.limit(), 24);
        epoch(&controller, 14.0, 1.0);
        assert_eq!(controller.limit(), 32);
        assert!(controller.lock().trial.is_none());
        assert!(controller.lock().hold > 0);
    }

    #[tokio::test(start_paused = true)]
    async fn modest_losses_and_successful_shrinks_still_require_a_pair() {
        for (rate, accepted) in [(18.0, false), (19.5, true)] {
            let controller = stable();
            probe(&controller, Direction::Down);
            epoch(&controller, rate, 1.0);
            assert_eq!(controller.limit(), 24);
            assert!(controller.lock().trial.is_some());
            epoch(&controller, rate, 1.0);
            assert_eq!(
                controller.lock().reference.unwrap().limit,
                if accepted { 24 } else { 32 }
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn failed_probes_in_both_directions_back_off_before_trying_again() {
        let controller = stable();
        probe(&controller, Direction::Up);
        let mut state = controller.lock();
        state.apply(measurement(20.0), Instant::now(), &controller.0);
        assert_eq!(state.limit, 32);
        let first_hold = state.hold;
        assert!(first_hold > 0);
        assert_eq!(state.backoff, first_hold);
        for _ in 0..first_hold {
            state.apply(measurement(20.0), Instant::now(), &controller.0);
            assert_eq!(state.limit, 32);
            assert!(state.trial.is_none());
        }
        state.apply(measurement(20.0), Instant::now(), &controller.0);
        assert_eq!(state.limit, 24);
        state.apply(measurement(14.0), Instant::now(), &controller.0);
        assert_eq!(state.limit, 32);
        assert!(state.hold >= first_hold);
        assert!(state.backoff > state.hold);
        let second_hold = state.hold;
        for _ in 0..second_hold {
            state.apply(measurement(20.0), Instant::now(), &controller.0);
            assert_eq!(state.limit, 32);
        }
        state.apply(measurement(20.0), Instant::now(), &controller.0);
        assert_eq!(
            state.limit, 40,
            "failed growth must retain the smaller step"
        );
        let backoff = state.backoff;
        state.apply(measurement(20.0), Instant::now(), &controller.0);
        assert!(state.hold > first_hold);
        assert_eq!(
            state.backoff, backoff,
            "only a losing shrink escalates the cooldown"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_valid_capacity_drop_can_override_probe_cooldown() {
        let controller = stable();
        let mut state = controller.lock();
        state.hold = 8;
        state.backoff = 8;
        let mut slow = measurement(4.0);
        slow.latency = Duration::from_millis(500);
        state.apply(slow, Instant::now(), &controller.0);
        assert_eq!(state.limit, 24);
        assert_eq!(state.peak_rate, slow.rate);
        assert_eq!(state.backoff, 2);
        state.apply(slow, Instant::now(), &controller.0);
        assert_eq!(state.reference.unwrap().limit, 24);
        assert!(state.limit < 24);
    }

    #[tokio::test(start_paused = true)]
    async fn recovery_crossing_an_epoch_does_not_get_absorbed_into_the_reference() {
        for crosses_epoch in [true, false] {
            let controller = Controller::new(
                Window::Adaptive {
                    initial: 9,
                    min: 4,
                    max: 128,
                },
                BLOCK,
                BLOCK * 128,
            );
            let mut state = controller.lock();
            let mut before = measurement(4.0);
            before.latency = Duration::from_secs_f64(0.1408);
            before.noise = 0.002;
            state.reference = Some(Reference {
                limit: 9,
                sample: before,
            });
            state.peak_rate = before.rate;
            state.fast = false;
            state.next = Direction::Down;
            state.backoff = 4;
            if crosses_epoch {
                // Real diagnostic values: +21% rate is below the noise-adjusted
                // drift threshold (24%). Preserve the stable reference to recheck.
                let mut mixed = measurement(4.84);
                mixed.latency = Duration::from_secs_f64(0.1166);
                mixed.noise = 0.12;
                state.apply(mixed, Instant::now(), &controller.0);
                assert_eq!(state.limit, 9);
                assert!(state.trial.is_none());
                assert_eq!(state.reference.unwrap().sample.rate, before.rate);
            } else {
                state.hold = 8;
                state.backoff = 8;
            }
            // Both a larger recovery after the mixed pair, and a smaller but clear
            // improvement (<20%), must end cooldown and validate growth.
            let mut recovering = measurement(if crosses_epoch { 5.38 } else { 4.5 });
            recovering.latency = Duration::from_secs_f64(if crosses_epoch { 0.105 } else { 0.125 });
            recovering.noise = 0.003;
            state.apply(recovering, Instant::now(), &controller.0);
            assert_eq!(state.limit, 18, "recovery must try growth before a shrink");
            assert_eq!(state.backoff, 2);
            assert!(state
                .trial
                .as_ref()
                .is_some_and(|t| t.direction == Direction::Up));
            assert_eq!(
                state.reference.unwrap().limit,
                9,
                "growth is not yet accepted"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_idle_still_discards_an_unverified_probe_and_stale_reference() {
        let controller = stable();
        probe(&controller, Direction::Up);
        controller.activity(false);
        tokio::time::advance(Duration::from_secs(1)).await;
        controller.activity(true);
        assert_eq!(controller.limit(), 32);
        let state = controller.lock();
        assert!(state.reference.is_none());
        assert!(state.trial.is_none());
        assert!(state.fast);
        assert_eq!(state.peak_rate, 0.0);
        assert_eq!(state.hold, 0);
    }
}
