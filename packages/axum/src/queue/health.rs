//! Share one in-flight health check per queue. A timed-out check stays
//! registered until both Redis commands settle, so polling a disconnected
//! server never creates an unbounded backlog.
use bullmq::Queue;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::watch;

type Health = Option<(bool, u64)>;
type Checks = HashMap<usize, watch::Receiver<Health>>;
static PENDING: LazyLock<Mutex<Checks>> = LazyLock::new(Mutex::default);

pub(super) async fn read(queue: &Arc<Queue>) -> Health {
    let id = Arc::as_ptr(queue) as usize;
    let mut pending = {
        let mut all = PENDING.lock().ok()?;
        // An earlier runtime can shut down during the check and drop the
        // sender. A queue later allocated at this address needs a new check.
        if all.get(&id).is_some_and(|rx| rx.has_changed().is_err()) {
            all.remove(&id);
        }
        all.entry(id)
            .or_insert_with(|| {
                let q = queue.clone();
                let (tx, rx) = watch::channel(None);
                tokio::spawn(async move {
                    let check = async { tokio::join!(q.is_paused(), q.get_failed_count()) };
                    tokio::pin!(check);
                    let result = tokio::select! {
                        (paused,failed)=&mut check=>paused.ok().zip(failed.ok()),
                        _=tokio::time::sleep(Duration::from_secs(1))=>{
                            tx.send_replace(None);
                            let _ = check.await;
                            None
                        }
                    };
                    if let Ok(mut all) = PENDING.lock() {
                        all.remove(&id);
                    }
                    tx.send_replace(result);
                });
                rx
            })
            .clone()
    };
    pending.changed().await.ok()?;
    *pending.borrow_and_update()
}
