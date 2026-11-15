# Intermediate measurements

These runs are excluded from the final comparison and `summary.json`.

- `feedback-model-initial.*`: early feedback implementation before startup and
  caller-staging corrections.
- `real-legacy/`, `real-feedback/`: first real comparison, before adding window
  traces. The feedback loopback run overlapped a short model run and must not
  be used as an isolated CPU/throughput measurement.
- `real-feedback-small-step/`: a rejected candidate with an extra intermediate
  upward probe after failed doubling. It showed no stable benefit and was removed.

Use the parent directory's final model files and `real-legacy/` / `real-feedback/`
for the reported results. The final real measurements ran without concurrent
model, build, or test workloads launched by this task.
