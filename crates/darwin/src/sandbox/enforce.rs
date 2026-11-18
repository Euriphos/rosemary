//! Guest-operation checks at the boundary before host work is performed.

use std::ffi::CStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use super::{Decision, PolicyQuery, VnodeType, decide, is_applied};

fn refuse() -> bool {
    crate::errno::set(libc::EPERM);
    false
}

/// Check one fully-formed guest operation, setting the Darwin-visible errno on
/// denial.
pub fn permit(query: PolicyQuery<'_>) -> bool {
    match decide(query) {
        Decision::Allow => true,
        Decision::Deny { .. } => refuse(),
    }
}

/// Check an operation against the guest spelling of one path.
pub fn permit_path(operation: u16, path: &CStr, vnode: Option<VnodeType>) -> bool {
    if !is_applied() {
        return true;
    }
    let Ok(path) = path.to_str() else {
        return refuse();
    };
    let mut query = PolicyQuery::new(operation).text(path);
    if let Some(vnode) = vnode {
        query = query.vnode(vnode);
    }
    permit(query)
}

fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => normalized.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
            Component::Prefix(_) => unreachable!("Unix paths have no prefixes"),
        }
    }
    normalized
}

/// [`permit_path`] for a guest path interpreted relative to a descriptor.
pub fn permit_path_at(
    operation: u16,
    dirfd: libc::c_int,
    path: &CStr,
    vnode: Option<VnodeType>,
) -> bool {
    if !is_applied() || path.to_bytes().first() == Some(&b'/') {
        return permit_path(operation, path, vnode);
    }
    let dirfd = match dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    let base = match dirfd {
        libc::AT_FDCWD => std::env::current_dir().ok(),
        fd => starnix::fd::resolved(fd),
    };
    let Some(base) = base else {
        return refuse();
    };
    let host = prefix::ns::to_host_at(dirfd, path);
    let host = if host.to_bytes().first() == Some(&b'/') {
        PathBuf::from(std::ffi::OsStr::from_bytes(host.to_bytes()))
    } else {
        base.join(std::ffi::OsStr::from_bytes(host.to_bytes()))
    };
    let host = normalize(&host);
    let Some(guest) = prefix::ns::to_guest(&host) else {
        return refuse();
    };
    let Some(guest) = guest.to_str() else {
        return refuse();
    };
    let mut query = PolicyQuery::new(operation).text(guest);
    if let Some(vnode) = vnode {
        query = query.vnode(vnode);
    }
    permit(query)
}

/// Check a file operation on an existing descriptor.
///
/// A pathname-backed descriptor must have a guest spelling.
pub fn permit_fd(operation: u16, fd: libc::c_int) -> bool {
    if !is_applied() {
        return true;
    }
    // SAFETY: a zeroed host stat record and a caller-owned descriptor.
    let mut status: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &raw mut status) } != 0 {
        // Preserve the descriptor syscall's own EBADF or related error.
        return true;
    }
    let kind = status.st_mode & libc::S_IFMT;
    if matches!(kind, 0 | libc::S_IFSOCK) {
        return true;
    }
    let Some(host) = starnix::fd::resolved(fd).filter(|path| path.is_absolute()) else {
        // Anonymous pipes have no pathname. A named FIFO can still have one.
        if kind == libc::S_IFIFO {
            return true;
        }
        return refuse();
    };
    let Some(guest) = prefix::ns::to_guest(&host) else {
        return refuse();
    };
    let Some(guest) = guest.to_str() else {
        return refuse();
    };
    let query = PolicyQuery::new(operation).text(guest);
    permit(match kind {
        libc::S_IFREG => query.vnode(VnodeType::RegularFile),
        libc::S_IFCHR => query.vnode(VnodeType::CharacterDevice),
        _ => query,
    })
}
