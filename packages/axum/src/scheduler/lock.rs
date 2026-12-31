//! Serialize updates and deletes with the Node adapters, including when
//! operators use different dashboard instances during a rolling upgrade.
use crate::{Entry, Error, Result};
use sha2::{Digest, Sha256};
use tokio::time::{Duration, Instant, sleep};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(30);
const WAIT: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_millis(25);
const LOST: &str = "Lost the job scheduler mutation lock";

async fn owned(entry: &Entry, key: &str, token: &str, renew: bool) -> Result<()> {
    let script = if renew {
        "if redis.call('get',KEYS[1]) == ARGV[1] then return redis.call('pexpire',KEYS[1],ARGV[2]) end return 0"
    } else {
        "if redis.call('get',KEYS[1]) == ARGV[1] then return redis.call('del',KEYS[1]) end return 0"
    };
    let ok: bool = entry
        .queue
        .connection()
        .cmd(
            redis::cmd("EVAL")
                .arg(script)
                .arg(1)
                .arg(key)
                .arg(token)
                .arg(TTL.as_millis() as u64),
        )
        .await?;
    if ok {
        Ok(())
    } else {
        Err(Error::internal(LOST))
    }
}

pub(super) async fn run<T>(
    entry: &Entry,
    scheduler: &str,
    operation: impl Future<Output = Result<T>>,
) -> Result<T> {
    let hash = Sha256::digest(scheduler.as_bytes());
    let key = entry
        .queue
        .keys()
        .job_key(&format!("queuedash:scheduler-lock:{hash:x}"));
    let token = Uuid::new_v4().to_string();
    let deadline = Instant::now() + WAIT;
    loop {
        let acquired: Option<String> = entry
            .queue
            .connection()
            .cmd(
                redis::cmd("SET")
                    .arg(&key)
                    .arg(&token)
                    .arg("PX")
                    .arg(TTL.as_millis() as u64)
                    .arg("NX"),
            )
            .await?;
        if acquired.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(Error::internal(
                "Timed out waiting to update the job scheduler",
            ));
        }
        sleep(RETRY).await;
    }
    tokio::pin!(operation);
    let result = loop {
        tokio::select! {
            value=&mut operation => break value,
            _=sleep(TTL/3)=>{
                if let Err(error)=owned(entry,&key,&token,true).await {
                    break Err(error)
                }
            }
        }
    };
    let released = owned(entry, &key, &token, false).await;
    let value = result?;
    released?;
    Ok(value)
}
