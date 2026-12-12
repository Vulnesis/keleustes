//! Screen service (harnesses.md): the live terminal of a harness session.
//! The node streams its (already scrubbed) output up; Keleustes keeps the
//! last open frame and a bounded replay per session and fans output out to
//! UI subscribers. Keys never travel here: they go through the session's
//! inbox as `Command{name:"key"}`. With no viewer the node is told to pause.

use crate::server::{Hub, authenticate};
use crate::sessions::status;
use kls_proto::v1::{self as pb, screen_down, screen_server::Screen, screen_up};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::{broadcast, mpsc};
use tokio_stream::Stream;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};

/// Replay kept per session.
const MAX_REPLAY: usize = 256 * 1024;
/// Largest output chunk accepted.
const MAX_CHUNK: usize = 32 * 1024;

struct State {
    node_id: String,
    replay: Mutex<(Vec<u8>, u64, Option<pb::ScreenSize>)>,
    tx: broadcast::Sender<Vec<u8>>,
    down: mpsc::Sender<Result<pb::ScreenDown, Status>>,
}

static SCREENS: LazyLock<Mutex<HashMap<String, Arc<State>>>> = LazyLock::new(Mutex::default);

impl State {
    fn new(
        node_id: &str,
        offset: u64,
        down: mpsc::Sender<Result<pb::ScreenDown, Status>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            node_id: node_id.into(),
            replay: Mutex::new((Vec::new(), offset, None)),
            tx: broadcast::channel(256).0,
            down,
        })
    }

    /// Keeps `b`, which starts at `at`, and shows it; false when nobody
    /// watches.
    fn output(&self, b: Vec<u8>, at: u64) -> bool {
        {
            let mut r = self.replay.lock().unwrap();
            r.0.extend_from_slice(&b);
            let over = r.0.len().saturating_sub(MAX_REPLAY);
            r.0.drain(..over);
            r.1 = at.max(r.1) + b.len() as u64;
        }
        self.tx.send(b).is_ok()
    }
}

/// Takes a session's screen off the list, unless another took its place.
fn remove(sid: &str, st: &Arc<State>) {
    let mut all = SCREENS.lock().unwrap();
    if all.get(sid).is_some_and(|s| Arc::ptr_eq(s, st)) {
        all.remove(sid);
    }
}

/// The screen of a session that runs in this process. Dropping it ends it.
pub struct LocalScreen {
    sid: String,
    st: Arc<State>,
    down: mpsc::Receiver<Result<pb::ScreenDown, Status>>,
}

impl LocalScreen {
    pub fn output(&self, bytes: &[u8]) {
        for b in bytes.chunks(MAX_CHUNK) {
            self.st.output(b.to_vec(), 0);
        }
    }

    /// The next size a viewer asks for. May be dropped and called again.
    pub async fn resized(&mut self) -> (u16, u16) {
        loop {
            match self.down.recv().await {
                Some(Ok(pb::ScreenDown {
                    body: Some(screen_down::Body::Resize(s)),
                })) => {
                    self.st.replay.lock().unwrap().2 = Some(s);
                    return (s.cols as u16, s.rows as u16);
                }
                Some(_) => {}
                None => std::future::pending().await,
            }
        }
    }
}

impl Drop for LocalScreen {
    fn drop(&mut self) {
        remove(&self.sid, &self.st);
    }
}

/// What a viewer gets: the replay, the offset after it, its size, and the
/// live output.
pub struct Attached {
    pub replay: Vec<u8>,
    pub offset: u64,
    pub size: Option<(u32, u32)>,
    pub rx: broadcast::Receiver<Vec<u8>>,
}

impl Hub {
    /// Attaches a viewer to a harness session's screen (audited as the
    /// owner's), or `None` when the node streams none. The UI thread calls
    /// this outside the runtime, so the audit write is spawned on `rt`.
    pub fn screen(&self, rt: &tokio::runtime::Handle, session_id: &str) -> Option<Attached> {
        let st = SCREENS.lock().unwrap().get(session_id).cloned()?;
        let rx = st.tx.subscribe();
        let (replay, offset, size) = st.replay.lock().unwrap().clone();
        let _ = st.down.try_send(Ok(pb::ScreenDown {
            body: Some(screen_down::Body::Pause(false)),
        }));
        let core = self.core().clone();
        let sid = session_id.to_string();
        rt.spawn(async move {
            if let Err(e) = core.screen_attached(&sid, "owner").await {
                tracing::warn!("screen attached: {e:#}");
            }
        });
        Some(Attached {
            replay,
            offset,
            size: size.map(|s| (s.cols, s.rows)),
            rx,
        })
    }

    /// Opens the screen of a session this process runs itself.
    pub fn local_screen(
        &self,
        node_id: &str,
        session_id: &str,
        cols: u16,
        rows: u16,
    ) -> LocalScreen {
        let (down, rx) = mpsc::channel(16);
        let st = State::new(node_id, 0, down);
        st.replay.lock().unwrap().2 = Some(pb::ScreenSize {
            cols: cols.into(),
            rows: rows.into(),
        });
        let sid = session_id.to_string();
        SCREENS.lock().unwrap().insert(sid.clone(), st.clone());
        LocalScreen { sid, st, down: rx }
    }

    /// Asks the node to resize a session's terminal.
    pub fn screen_resize(&self, session_id: &str, cols: u32, rows: u32) -> bool {
        let Some(st) = SCREENS.lock().unwrap().get(session_id).cloned() else {
            return false;
        };
        st.down
            .try_send(Ok(pb::ScreenDown {
                body: Some(screen_down::Body::Resize(pb::ScreenSize {
                    cols: cols.clamp(20, 400),
                    rows: rows.clamp(5, 200),
                })),
            }))
            .is_ok()
    }

    /// Whether a session's screen is being streamed now.
    pub fn screen_live(&self, session_id: &str) -> bool {
        SCREENS.lock().unwrap().contains_key(session_id)
    }
}

pub struct Svc {
    pub hub: Hub,
}

type DownStream = Pin<Box<dyn Stream<Item = Result<pb::ScreenDown, Status>> + Send>>;

#[tonic::async_trait]
impl Screen for Svc {
    type StreamStream = DownStream;

    async fn stream(
        &self,
        req: Request<Streaming<pb::ScreenUp>>,
    ) -> Result<Response<Self::StreamStream>, Status> {
        let node = authenticate(&self.hub, &req).await?;
        let mut up = req.into_inner();
        let first = up
            .message()
            .await?
            .ok_or_else(|| Status::invalid_argument("empty screen stream"))?;
        let sid = first.session_id.clone();
        self.hub
            .core()
            .owned_session(&node, &sid)
            .await
            .map_err(status)?;
        let (down, rx) = mpsc::channel(16);
        let st = State::new(&node, first.offset, down.clone());
        if let Some(old) = SCREENS.lock().unwrap().insert(sid.clone(), st.clone())
            && old.node_id != node
        {
            tracing::warn!(%sid, "screen taken over by another node");
        }
        // Nobody watches yet.
        let _ = down.try_send(Ok(pb::ScreenDown {
            body: Some(screen_down::Body::Pause(true)),
        }));
        tokio::spawn(async move {
            let mut next = Some(first);
            loop {
                let m = match next.take() {
                    Some(m) => m,
                    None => match up.message().await {
                        Ok(Some(m)) => m,
                        _ => break,
                    },
                };
                if m.session_id != sid && !m.session_id.is_empty() {
                    break;
                }
                match m.body {
                    Some(screen_up::Body::Open(o)) => {
                        let mut r = st.replay.lock().unwrap();
                        let keep = o.replay.len().saturating_sub(MAX_REPLAY);
                        r.0 = o.replay[keep..].to_vec();
                        r.1 = m.offset;
                        r.2 = o.size;
                    }
                    Some(screen_up::Body::Output(b)) if b.len() <= MAX_CHUNK => {
                        if !st.output(b, m.offset) {
                            let _ = st.down.try_send(Ok(pb::ScreenDown {
                                body: Some(screen_down::Body::Pause(true)),
                            }));
                        }
                    }
                    Some(screen_up::Body::Size(s)) => st.replay.lock().unwrap().2 = Some(s),
                    Some(screen_up::Body::Exit(_)) => break,
                    _ => {}
                }
            }
            remove(&sid, &st);
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_screen_of_this_process_is_shown_and_resized() {
        let dir = tempfile::tempdir().unwrap();
        let core = kls_core::Core::open(dir.path(), None).await.unwrap();
        let hub = crate::hub(core).await.unwrap();
        let rt = tokio::runtime::Handle::current();
        let sid = "screen-local";
        let mut s = hub.local_screen("n", sid, 120, 40);
        s.output(b"before");
        let mut a = hub.screen(&rt, sid).unwrap();
        assert_eq!((a.replay.as_slice(), a.offset), (&b"before"[..], 6));
        assert_eq!(a.size, Some((120, 40)));
        s.output(b"after");
        assert_eq!(a.rx.recv().await.unwrap(), b"after");
        assert!(hub.screen_resize(sid, 90, 30));
        assert_eq!(s.resized().await, (90, 30));
        drop(s);
        assert!(!hub.screen_live(sid));
    }

    /// The UI thread is not in the runtime: attaching from it must not
    /// panic, and must still be audited.
    #[tokio::test]
    async fn attach_from_outside_the_runtime_is_audited() {
        let dir = tempfile::tempdir().unwrap();
        let core = kls_core::Core::open(dir.path(), None).await.unwrap();
        let hub = crate::hub(core.clone()).await.unwrap();
        let sid = "screen-outside-runtime";
        let (down, _down_rx) = mpsc::channel(16);
        let (tx, _) = broadcast::channel(16);
        SCREENS.lock().unwrap().insert(
            sid.into(),
            Arc::new(State {
                node_id: "n".into(),
                replay: Mutex::new((b"hi".to_vec(), 2, None)),
                tx,
                down,
            }),
        );
        let rt = tokio::runtime::Handle::current();
        let attached = std::thread::spawn(move || hub.screen(&rt, sid)).join();
        SCREENS.lock().unwrap().remove(sid);
        let attached = attached.expect("attach panicked").expect("no screen");
        assert_eq!(attached.replay, b"hi");
        assert_eq!(attached.offset, 2);
        for _ in 0..100 {
            let events = core.store().recent_events(50).await.unwrap();
            if events
                .iter()
                .any(|e| e.kind == kls_core::harness::kinds::SCREEN_ATTACHED)
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the attach was not audited");
    }
}
