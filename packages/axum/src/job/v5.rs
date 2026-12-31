//! BullMQ 5 moves waiting jobs to a separate list on pause. Upstream scripts
//! (MIT, see LICENSE-BullMQ and vendor.mjs) select the destination atomically
//! even when another process changes the queue's state during an action.
use super::*;

pub(crate) async fn set_paused(e: &Entry, pause: bool) -> Result<()> {
    let k = e.queue.keys();
    let (src, dest, action) = if pause {
        (k.wait(), k.paused(), "paused")
    } else {
        (k.paused(), k.wait(), "resumed")
    };
    // The v5 script uses RENAME. A mixed-version producer could leave jobs in
    // both lists. Guard the rename in the same transaction to avoid losing jobs.
    const PAUSE: &str = concat!(
        "if redis.call('EXISTS',KEYS[1],KEYS[2]) == 2 then return -1 end\n",
        include_str!("v5/pause.lua")
    );
    let result: Option<i64> = e
        .queue
        .connection()
        .cmd(
            redis::cmd("EVAL")
                .arg(PAUSE)
                .arg(7)
                .arg(src)
                .arg(dest)
                .arg(k.meta())
                .arg(k.prioritized())
                .arg(k.events())
                .arg(k.delayed())
                .arg(k.marker())
                .arg(action),
        )
        .await?;
    if result == Some(-1) {
        return Err(Error::bad(
            "BullMQ 5 cannot move jobs while both waiting and paused lists contain jobs",
        ));
    }
    Ok(())
}

async fn transition(e: &Entry, cmd: &mut redis::Cmd, expected: i64) -> Result<()> {
    let result: i64 = e.queue.connection().cmd(cmd).await?;
    if result != expected {
        return Err(Error::internal("Queue operation failed"));
    }
    Ok(())
}

pub(super) async fn retry(e: &Entry, id: &str, lifo: bool) -> Result<()> {
    let k = e.queue.keys();
    transition(
        e,
        redis::cmd("EVAL")
            .arg(include_str!("v5/reprocessJob.lua"))
            .arg(8)
            .arg(k.job_key(id))
            .arg(k.events())
            .arg(k.failed())
            .arg(k.wait())
            .arg(k.meta())
            .arg(k.paused())
            .arg(k.active())
            .arg(k.marker())
            .arg(id)
            .arg(if lifo { "RPUSH" } else { "LPUSH" })
            .arg("failedReason")
            .arg("failed")
            .arg("0")
            .arg("0"),
        1,
    )
    .await
}

pub(super) async fn promote(e: &Entry, id: &str) -> Result<()> {
    let k = e.queue.keys();
    transition(
        e,
        redis::cmd("EVAL")
            .arg(include_str!("v5/promote.lua"))
            .arg(9)
            .arg(k.delayed())
            .arg(k.wait())
            .arg(k.paused())
            .arg(k.meta())
            .arg(k.prioritized())
            .arg(k.active())
            .arg(k.pc())
            .arg(k.events())
            .arg(k.marker())
            .arg(k.key_prefix())
            .arg(id),
        0,
    )
    .await
}

pub(super) async fn change_priority(e: &Entry, id: &str, priority: i64) -> Result<()> {
    let k = e.queue.keys();
    transition(
        e,
        redis::cmd("EVAL")
            .arg(include_str!("v5/changePriority.lua"))
            .arg(7)
            .arg(k.wait())
            .arg(k.paused())
            .arg(k.meta())
            .arg(k.prioritized())
            .arg(k.active())
            .arg(k.pc())
            .arg(k.marker())
            .arg(priority)
            .arg(k.key_prefix())
            .arg(id)
            .arg("0"),
        0,
    )
    .await
}
