//! Irreversible per-process sandbox policy state.

use std::fmt;
use std::sync::OnceLock;

use super::{CompiledPolicy, Decision, PolicyQuery};

struct State {
    policy: OnceLock<CompiledPolicy>,
}

impl State {
    const fn new() -> Self {
        Self {
            policy: OnceLock::new(),
        }
    }

    fn apply(&self, policy: CompiledPolicy) -> Result<(), ApplyError> {
        self.policy.set(policy).map_err(|_| ApplyError)
    }

    fn is_applied(&self) -> bool {
        self.policy.get().is_some()
    }

    fn decide(&self, query: PolicyQuery<'_>) -> Decision {
        self.policy
            .get()
            .map_or(Decision::Allow, |policy| policy.decide(query))
    }
}

static STATE: State = State::new();

/// Applying a second sandbox policy is forbidden, as it is in the recovered
/// kernel preflight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApplyError;

impl fmt::Display for ApplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("sandbox policy is already applied")
    }
}

impl std::error::Error for ApplyError {}

/// Install this process's immutable policy. There is deliberately no reset.
pub fn apply(policy: CompiledPolicy) -> Result<(), ApplyError> {
    STATE.apply(policy)
}

/// Whether this process already has a policy.
pub fn is_applied() -> bool {
    STATE.is_applied()
}

/// Decide one guest operation. Before application, behavior remains
/// unsandboxed and therefore allowed.
pub fn decide(query: PolicyQuery<'_>) -> Decision {
    STATE.decide(query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{compile_source, operation};
    use std::sync::Arc;

    #[cfg(not(target_os = "macos"))]
    use std::ffi::CString;

    fn policy() -> CompiledPolicy {
        compile_source(
            "(version 1) (deny default) \
             (allow file-read-data (regex #\"^/allowed(/|$)\"))",
            &[],
        )
        .unwrap()
    }

    #[test]
    fn local_state_is_unsandboxed_then_irreversibly_applied() {
        let state = State::new();
        let denied = PolicyQuery::new(operation::FILE_READ_DATA).text("/secret");
        assert_eq!(state.decide(denied), Decision::Allow);
        assert!(!state.is_applied());

        state.apply(policy()).unwrap();
        assert!(state.is_applied());
        assert_eq!(state.decide(denied), Decision::Deny { no_log: false });
        assert_eq!(state.apply(policy()), Err(ApplyError));
        assert_eq!(state.decide(denied), Decision::Deny { no_log: false });
    }

    #[test]
    fn immutable_policy_supports_concurrent_match_queries() {
        let state = Arc::new(State::new());
        state.apply(policy()).unwrap();
        let workers = (0..8)
            .map(|worker| {
                let state = state.clone();
                std::thread::spawn(move || {
                    for index in 0..200 {
                        let allowed = format!("/allowed/{worker}/{index}");
                        assert_eq!(
                            state
                                .decide(PolicyQuery::new(operation::FILE_READ_DATA).text(&allowed)),
                            Decision::Allow
                        );
                        assert_eq!(
                            state.decide(
                                PolicyQuery::new(operation::FILE_READ_DATA).text("/denied")
                            ),
                            Decision::Deny { no_log: false }
                        );
                    }
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().unwrap();
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn applied_policy_enforces_guest_paths_and_preopened_descriptors_child() {
        if std::env::var_os("ROSEMARY_SANDBOX_ENFORCEMENT_CHILD").is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "rosemary-sandbox-enforcement-{}",
            std::process::id()
        ));
        let readable = root.join("readable");
        let writable = root.join("writable");
        let denied = root.join("denied");
        std::fs::create_dir_all(&readable).unwrap();
        std::fs::create_dir_all(&writable).unwrap();
        std::fs::create_dir_all(&denied).unwrap();
        let readable_file = readable.join("value");
        let writable_file = writable.join("value");
        let denied_file = denied.join("value");
        std::fs::write(&readable_file, b"readable").unwrap();
        std::fs::write(&writable_file, b"before").unwrap();
        std::fs::write(&denied_file, b"denied").unwrap();

        let readable_c = CString::new(readable_file.as_os_str().as_encoded_bytes()).unwrap();
        let writable_c = CString::new(writable_file.as_os_str().as_encoded_bytes()).unwrap();
        let denied_c = CString::new(denied_file.as_os_str().as_encoded_bytes()).unwrap();
        // Open both denied capabilities before applying. The descriptor checks
        // must still stop the later data operation.
        let preopened_read =
            unsafe { crate::stat::open(denied_c.as_ptr(), crate::fcntl::oflag::O_RDONLY, 0) };
        let preopened_write =
            unsafe { crate::stat::open(denied_c.as_ptr(), crate::fcntl::oflag::O_WRONLY, 0) };
        let readable_dir = unsafe {
            libc::open(
                CString::new(readable.as_os_str().as_encoded_bytes())
                    .unwrap()
                    .as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY,
            )
        };
        let denied_dir = unsafe {
            libc::open(
                CString::new(denied.as_os_str().as_encoded_bytes())
                    .unwrap()
                    .as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY,
            )
        };
        assert!(preopened_read >= 0 && preopened_write >= 0);
        assert!(readable_dir >= 0 && denied_dir >= 0);
        let mut pipe = [-1; 2];
        assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);

        let policy = compile_source(
            &format!(
                "(version 1) (deny default (with no-log)) \
                 (allow file-read* (subpath \"{}\")) \
                 (allow file-write* (subpath \"{}\"))",
                readable.display(),
                writable.display()
            ),
            &[],
        )
        .unwrap();
        apply(policy).unwrap();

        assert_eq!(unsafe { crate::fs::chmod(writable_c.as_ptr(), 0o600) }, 0);
        assert_eq!(unsafe { crate::fs::chmod(denied_c.as_ptr(), 0o600) }, -1);
        assert_eq!(crate::errno::get(), libc::EPERM);
        assert_eq!(unsafe { crate::fs::truncate(writable_c.as_ptr(), 1) }, 0);
        assert_eq!(unsafe { crate::fs::truncate(denied_c.as_ptr(), 1) }, -1);
        assert_eq!(crate::errno::get(), libc::EPERM);
        assert_eq!(unsafe { crate::fs::lchflags(writable_c.as_ptr(), 0) }, -1);
        assert_eq!(crate::errno::get(), libc::ENOTSUP);
        assert_eq!(unsafe { crate::fs::lchflags(denied_c.as_ptr(), 0) }, -1);
        assert_eq!(crate::errno::get(), libc::EPERM);
        assert_eq!(crate::fs::fchown(preopened_write, u32::MAX, u32::MAX), -1);
        assert_eq!(crate::errno::get(), libc::EPERM);

        let allowed_read =
            unsafe { crate::stat::open(readable_c.as_ptr(), crate::fcntl::oflag::O_RDONLY, 0) };
        assert!(allowed_read >= 0);
        let mut buffer = [0_u8; 16];
        let host_path = starnix::fd::path(allowed_read);
        let guest_path = host_path.as_deref().and_then(prefix::ns::to_guest);
        let read =
            unsafe { crate::fdio::read(allowed_read, buffer.as_mut_ptr().cast(), buffer.len()) };
        assert_eq!(
            read,
            8,
            "host path {host_path:?}, guest path {guest_path:?}, errno {}",
            crate::errno::get()
        );
        assert_eq!(&buffer[..8], b"readable");
        let relative = c"value";
        let relative_read = unsafe {
            crate::stat::openat(
                readable_dir,
                relative.as_ptr(),
                crate::fcntl::oflag::O_RDONLY,
                0,
            )
        };
        assert!(relative_read >= 0);
        assert_eq!(
            unsafe {
                crate::stat::openat(
                    denied_dir,
                    relative.as_ptr(),
                    crate::fcntl::oflag::O_RDONLY,
                    0,
                )
            },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EPERM);

        assert!(crate::sandbox::permit_fd(
            operation::FILE_READ_METADATA,
            readable_dir
        ));
        assert!(!crate::sandbox::permit_fd(
            operation::FILE_READ_METADATA,
            denied_dir
        ));
        assert_eq!(crate::errno::get(), libc::EPERM);
        assert!(crate::sandbox::permit_fd(
            operation::FILE_READ_DATA,
            pipe[0]
        ));

        assert_eq!(
            unsafe { crate::stat::open(denied_c.as_ptr(), crate::fcntl::oflag::O_RDONLY, 0) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EPERM);
        assert_eq!(
            unsafe { crate::fdio::read(preopened_read, buffer.as_mut_ptr().cast(), buffer.len()) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EPERM);

        let allowed_write =
            unsafe { crate::stat::open(writable_c.as_ptr(), crate::fcntl::oflag::O_WRONLY, 0) };
        assert!(allowed_write >= 0);
        assert_eq!(
            unsafe { crate::net::socket::write(allowed_write, b"ok".as_ptr().cast(), 2) },
            2
        );
        assert_eq!(
            unsafe { crate::net::socket::write(preopened_write, b"no".as_ptr().cast(), 2) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EPERM);

        for fd in [
            preopened_read,
            preopened_write,
            readable_dir,
            denied_dir,
            relative_read,
            allowed_read,
            allowed_write,
            pipe[0],
            pipe[1],
        ] {
            unsafe { libc::close(fd) };
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn applied_policy_enforces_guest_paths_and_preopened_descriptors() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sandbox::state::tests::applied_policy_enforces_guest_paths_and_preopened_descriptors_child",
            ])
            .env("ROSEMARY_SANDBOX_ENFORCEMENT_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
