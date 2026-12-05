//! `NodeFrame.native`: a host's native harness sessions, read off the wire
//! for [`kls_core::native`], which cleans and stores them.

use kls_core::native::NativeFrame;
use kls_proto::v1 as pb;
use kls_store::native::NativeSession;

/// The frame as the core takes it. Values are copied as sent; the core
/// cleans them (untrusted host text).
pub fn of(n: pb::NativeSessions) -> NativeFrame {
    NativeFrame {
        full: n.full,
        upsert: n
            .upsert
            .into_iter()
            .take(kls_core::native::MAX_PER_NODE)
            .map(|s| NativeSession {
                key: s.key,
                harness: s.harness,
                native_id: s.native_id,
                format: s.format,
                cwd: s.cwd,
                title: s.title,
                modified_at: s.modified_ms,
                size: s.size_bytes,
                turns: i64::from(s.turns),
                live: s.live,
                live_pid: i64::from(s.live_pid),
                resumable: s.resumable,
                teleportable: s.teleportable,
                cwd_offered: s.cwd_offered,
                refusal: s.refusal,
                ..Default::default()
            })
            .collect(),
        removed: n
            .removed
            .into_iter()
            .take(kls_core::native::MAX_PER_NODE)
            .collect(),
        scanned_at: n.scanned_at_ms,
    }
}
