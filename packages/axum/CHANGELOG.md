# queuedash-axum

## 0.1.0

- [#128](https://github.com/alexbudure/queuedash/pull/128) adds an Axum 0.8 router for the QueueDash client. It supports BullMQ 5 and 6, queue and job actions, schedulers, flows, access controls, and shared sessions. Use `Entry::bullmq_v5()` for queues that move jobs to a separate list when paused.
