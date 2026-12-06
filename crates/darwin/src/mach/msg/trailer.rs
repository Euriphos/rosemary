use crate::audit::AuditToken;

use super::super::kern::{MACH_RCV_BODY_ERROR, MACH_RCV_INVALID_TRAILER};
use super::super::wire::PeerCredentials;

const SNAPSHOT_MAGIC: u64 = u64::from_le_bytes(*b"RSAUDT01");
const SNAPSHOT_VERSION: u32 = 1;
pub(super) const SNAPSHOT_SIZE: usize = 56;
const USER: u32 = 0;
const KERNEL: u32 = 1;

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    security: [u32; 2],
    audit: AuditToken,
}

impl Snapshot {
    pub(super) fn sender() -> Option<Self> {
        let audit = crate::audit::current_token()?;
        Some(Self {
            security: [audit.values[1], audit.values[2]],
            audit,
        })
    }

    fn kernel() -> Self {
        Self {
            security: [0, 1],
            audit: AuditToken::default(),
        }
    }

    pub(super) fn append(self, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&SNAPSHOT_MAGIC.to_le_bytes());
        bytes.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
        bytes.extend_from_slice(&USER.to_le_bytes());
        for word in self.security.into_iter().chain(self.audit.values) {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    }

    pub(super) fn parse(
        bytes: &[u8],
        end: usize,
        peer: Option<PeerCredentials>,
        local_notification: bool,
    ) -> Result<Option<Self>, i32> {
        // Kernel identity is synthesized exclusively from receiver-side
        // notification provenance. It is never read from the datagram.
        if local_notification {
            return Ok(Some(Self::kernel()));
        }
        let tail = &bytes[end..];
        if tail.len() < 8 || tail[..8] != SNAPSHOT_MAGIC.to_le_bytes() {
            return Ok(None);
        }
        if tail.len() != SNAPSHOT_SIZE || word(tail, 8) != SNAPSHOT_VERSION {
            return Err(MACH_RCV_BODY_ERROR);
        }
        let origin = word(tail, 12);
        if !matches!(origin, USER | KERNEL) {
            return Err(MACH_RCV_BODY_ERROR);
        }
        if origin == KERNEL {
            // Legacy wire metadata did not establish notification provenance.
            // Preserve body-only receive, but never supply a privileged token.
            return Ok(None);
        }
        let snapshot = Self {
            security: [word(tail, 16), word(tail, 20)],
            audit: AuditToken {
                values: std::array::from_fn(|i| word(tail, 24 + 4 * i)),
            },
        };
        // A USER message without a positive host/stated PID has no usable
        // identity; it cannot report the kernel's reserved PID zero.
        let Some(peer) = peer.filter(|peer| peer.pid > 0) else {
            return Ok(None);
        };
        let pid = crate::process::guest_pid(peer.pid);
        if pid <= 0 || snapshot.audit.values[5] != pid as u32 {
            return Err(MACH_RCV_BODY_ERROR);
        }
        // Only Linux authenticates the host PID through SCM_CREDENTIALS.
        // Portable transports have a stated PID; neither transport authenticates
        // the virtual credentials/session/generation in a USER snapshot. Those
        // are same-user HLE task metadata, kept at send time even if the sender
        // changes credentials or exits before the receive.
        Ok(Some(snapshot))
    }
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

pub(super) fn size(options: i32) -> usize {
    match (options as u32 >> 24) & 0xf {
        0 => 8,
        1 => 12,
        2 => 20,
        3 => 52,
        4 => 60,
        _ => 68,
    }
}

pub(super) fn rounded(size: usize) -> usize {
    (size + 3) & !3
}

pub(super) fn encode(
    size: usize,
    snapshot: Option<Snapshot>,
    sequence: u32,
    context: u64,
) -> Result<Vec<u8>, i32> {
    if size >= 20 && snapshot.is_none() {
        // Old or unauthenticated peers cannot supply a real sender snapshot.
        return Err(MACH_RCV_INVALID_TRAILER);
    }
    let mut bytes = vec![0; size];
    bytes[4..8].copy_from_slice(&(size as u32).to_le_bytes());
    if size >= 12 {
        bytes[8..12].copy_from_slice(&sequence.to_le_bytes());
    }
    if let Some(snapshot) = snapshot {
        if size >= 20 {
            for (i, value) in snapshot.security.into_iter().enumerate() {
                bytes[12 + i * 4..16 + i * 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        if size >= 52 {
            for (i, value) in snapshot.audit.values.into_iter().enumerate() {
                bytes[20 + i * 4..24 + i * 4].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    if size >= 60 {
        bytes[52..60].copy_from_slice(&context.to_le_bytes());
    }
    // FIXME (ACCURACY): MAC policy labels are not provided by the HLE kernel.
    Ok(bytes)
}
