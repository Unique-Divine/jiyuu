//! Each MCP server runs one projection at a time and retains four replies.
mod native;
use std::ffi::CString;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};

#[derive(PartialEq, Eq)]
struct Key {
    path: CString,
    project: CString,
    generation: String,
    entry: i64,
    target: i64,
    evidence: bool,
}

struct Snapshot {
    key: Key,
    indexed_at: CString,
    db_generation: CString,
    stamp: String,
}

type Analysis = Result<Vec<u8>, &'static str>;
struct Cached {
    key: Key,
    touched: u64,
    result: Analysis,
}

#[derive(Default)]
struct State {
    worker: Option<JoinHandle<Cached>>,
    cache: [Option<Cached>; 4],
}

#[derive(Default)]
struct Jobs {
    cancelled: Arc<AtomicBool>,
    state: Mutex<State>,
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(worker) = state.worker.take() {
            let _ = worker.join();
        }
    }
}

impl State {
    fn collect(&mut self) {
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(worker) = self.worker.take()
            && let Ok(result) = worker.join()
            && let Some(slot) = self
                .cache
                .iter_mut()
                .min_by_key(|slot| slot.as_ref().map_or(0, |c| c.touched))
        {
            *slot = Some(result);
        }
    }

    fn request(
        &mut self,
        snapshot: Snapshot,
        cancelled: &Arc<AtomicBool>,
    ) -> String {
        self.collect();
        let now = native::now();
        for cached in self.cache.iter_mut().flatten() {
            if cached.key != snapshot.key {
                continue;
            }
            match &cached.result {
                Ok(result) => {
                    cached.touched = now;
                    return envelope(&cached.key.generation, Some(Ok(result)));
                }
                Err(error) if now.wrapping_sub(cached.touched) < 5000 => {
                    return envelope(&cached.key.generation, Some(Err(error)));
                }
                _ => {}
            }
        }
        let generation = snapshot.key.generation.clone();
        if self.worker.is_none() {
            let cancelled = Arc::clone(cancelled);
            let worker = thread::Builder::new()
                .stack_size(native::stack_size())
                .spawn(move || {
                    let result = native::project(&snapshot, &cancelled);
                    let touched = native::now();
                    native::flush();
                    Cached {
                        key: snapshot.key,
                        touched,
                        result,
                    }
                });
            let Ok(worker) = worker else {
                return envelope(
                    &generation,
                    Some(Err("Could not start architecture analysis.")),
                );
            };
            self.worker = Some(worker);
        }
        envelope(&generation, None)
    }
}

fn envelope(generation: &str, result: Option<Result<&[u8], &str>>) -> String {
    let status = match result {
        None => "pending",
        Some(Ok(_)) => "ready",
        Some(Err(_)) => "failed",
    };
    let mut reply =
        format!(r#"{{"status":"{status}","generation":"{generation}""#);
    match result {
        None => reply.push_str(r#","retry_after_ms":500"#),
        Some(Err(message)) => {
            reply.push_str(r#","error":"#);
            reply.push_str(&serde_json::Value::from(message).to_string());
        }
        Some(Ok(bytes)) => {
            if let Ok(s) = str::from_utf8(bytes) {
                reply.push_str(r#","result":"#);
                reply.push_str(s);
            }
        }
    }
    reply.push('}');
    reply
}

#[test]
fn pending_has_no_result() {
    assert_eq!(
        envelope("abc", None),
        r#"{"status":"pending","generation":"abc","retry_after_ms":500}"#
    );
}
