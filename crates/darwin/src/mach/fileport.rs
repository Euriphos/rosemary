//! Fileports: Mach send rights that hold an open file description.

use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;

use super::kern::MACH_RCV_BODY_ERROR;
use super::space::{self, MACH_PORT_NULL, Name};

const SIGPIPE_SUPPRESSED: u32 = 1;

pub struct Fileport {
    pub(crate) identity: u64,
    #[cfg(not(target_os = "macos"))]
    fd: OwnedFd,
    #[cfg(target_os = "macos")]
    port: HostFileport,
    metadata: Option<FileMetadata>,
    sigpipe_suppressed: bool,
}

impl Fileport {
    #[cfg(not(target_os = "macos"))]
    pub(crate) fn fd(&self) -> libc::c_int {
        self.fd.as_raw_fd()
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn materialize(&self) -> Result<OwnedFd, libc::c_int> {
        self.port.makefd()
    }

    pub(crate) fn wire_flags(&self) -> u32 {
        u32::from(self.sigpipe_suppressed) * SIGPIPE_SUPPRESSED
    }

    /// Compare what the host can identify about these open descriptions.
    pub(crate) fn same_capability(&self, other: &Self) -> Option<bool> {
        if std::ptr::eq(self, other) {
            return Some(true);
        }
        if self.wire_flags() != other.wire_flags() {
            return Some(false);
        }
        #[cfg(target_os = "linux")]
        {
            let _host = crate::syscall::ScopedHostSyscallContext::new();
            /// Linux uapi `F_LINUX_SPECIFIC_BASE + 3`.
            const F_DUPFD_QUERY: libc::c_int = 1027;
            // SAFETY: both fileports own live descriptors.
            let same = unsafe { libc::fcntl(self.fd(), F_DUPFD_QUERY, other.fd()) };
            if same >= 0 {
                return Some(same == 1);
            }
        }

        // Equal metadata is not identity of an open description. A remote
        // macOS fileport has no host comparison oracle even for regular files;
        // POSIX shm can report identical zero device/inode/type fields.
        // Only a local receipt or Linux's F_DUPFD_QUERY proves equality.
        match (self.metadata, other.metadata) {
            (Some(a), Some(b)) if a != b => Some(false),
            _ => None,
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl Drop for Fileport {
    fn drop(&mut self) {
        crate::net::sockopt::forget(self.fd());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileMetadata {
    dev: libc::dev_t,
    ino: libc::ino_t,
    file_type: libc::mode_t,
    access: libc::c_int,
}

fn metadata(fd: libc::c_int) -> Option<FileMetadata> {
    let _host = crate::syscall::ScopedHostSyscallContext::new();
    let _errno = crate::errno::Held::now();
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    (flags >= 0 && unsafe { libc::fstat(fd, &mut stat) } == 0).then_some(FileMetadata {
        dev: stat.st_dev,
        ino: stat.st_ino,
        file_type: stat.st_mode & libc::S_IFMT,
        access: flags & libc::O_ACCMODE,
    })
}

#[cfg(target_os = "macos")]
struct HostFileport {
    name: libc::mach_port_t,
    owner_pid: i32,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    #[link_name = "fileport_makeport"]
    fn host_fileport_makeport(fd: libc::c_int, out: *mut libc::mach_port_t) -> libc::c_int;
    #[link_name = "fileport_makefd"]
    fn host_fileport_makefd(port: libc::mach_port_t) -> libc::c_int;
    #[link_name = "mach_port_deallocate"]
    fn host_mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::c_int;
    #[link_name = "mach_task_self_"]
    static HOST_MACH_TASK_SELF: libc::mach_port_t;
}

#[cfg(target_os = "macos")]
impl HostFileport {
    fn new(fd: libc::c_int) -> Result<Self, libc::c_int> {
        // XNU checks descriptor guards, file type, and confinement. Keeping
        // the accepted send right does not consume another descriptor slot.
        let _host = crate::syscall::ScopedHostSyscallContext::new();
        let mut port = 0;
        if unsafe { host_fileport_makeport(fd, &mut port) } != 0 {
            return Err(crate::errno::get());
        }
        Ok(Self {
            name: port,
            owner_pid: crate::process::host_self(),
        })
    }

    fn belongs_here(&self) -> bool {
        self.owner_pid == crate::process::host_self()
    }

    fn makefd(&self) -> Result<OwnedFd, libc::c_int> {
        // A copied Rust value is not a send right in the fork child's task.
        if !self.belongs_here() {
            return Err(libc::EINVAL);
        }
        let _host = crate::syscall::ScopedHostSyscallContext::new();
        // XNU returns a newly owned descriptor with FP_CLOEXEC.
        let fd = unsafe { host_fileport_makefd(self.name) };
        if fd < 0 {
            return Err(crate::errno::get());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

#[cfg(target_os = "macos")]
impl Drop for HostFileport {
    fn drop(&mut self) {
        if !self.belongs_here() {
            return;
        }
        let _host = crate::syscall::ScopedHostSyscallContext::new();
        let _errno = crate::errno::Held::now();
        // SAFETY: the host call created a send right in the current host task.
        unsafe { host_mach_port_deallocate(HOST_MACH_TASK_SELF, self.name) };
    }
}

#[cfg(not(target_os = "macos"))]
fn sendable(fd: libc::c_int) -> Result<(), libc::c_int> {
    let mut status: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut status) } != 0 {
        return Err(crate::errno::get());
    }
    match status.st_mode & libc::S_IFMT {
        libc::S_IFREG
        | libc::S_IFDIR
        | libc::S_IFCHR
        | libc::S_IFBLK
        | libc::S_IFIFO
        | libc::S_IFSOCK => Ok(()),
        _ => Err(libc::EINVAL),
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn duplicate_fd(fd: libc::c_int) -> Result<OwnedFd, libc::c_int> {
    let copied = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if copied < 0 {
        return Err(crate::errno::get());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(copied) })
}

#[cfg(any(not(target_os = "macos"), test))]
fn duplicate(fd: libc::c_int) -> Result<OwnedFd, libc::c_int> {
    let file = duplicate_fd(fd)?;
    crate::net::sockopt::inherit(fd, file.as_raw_fd());
    Ok(file)
}

fn created(fd: libc::c_int) -> Result<Arc<Fileport>, libc::c_int> {
    #[cfg(target_os = "macos")]
    let port = HostFileport::new(fd)?;
    #[cfg(not(target_os = "macos"))]
    let file = {
        sendable(fd)?;
        duplicate_fd(fd).map_err(|error| match error {
            libc::EBADF | libc::EINVAL => error,
            _ => libc::EAGAIN,
        })?
    };
    #[cfg(not(target_os = "macos"))]
    crate::net::sockopt::inherit(fd, file.as_raw_fd());
    Ok(Arc::new(Fileport {
        identity: super::wire::fresh_address(),
        sigpipe_suppressed: crate::net::sockopt::suppresses_sigpipe(fd),
        metadata: metadata(fd),
        #[cfg(not(target_os = "macos"))]
        fd: file,
        #[cfg(target_os = "macos")]
        port,
    }))
}

pub(crate) fn adopt(identity: u64, fd: OwnedFd, flags: u32) -> Result<Arc<Fileport>, i32> {
    let _errno = crate::errno::Held::now();
    if identity == 0 || flags & !SIGPIPE_SUPPRESSED != 0 {
        return Err(MACH_RCV_BODY_ERROR);
    }
    #[cfg(target_os = "macos")]
    let port = HostFileport::new(fd.as_raw_fd()).map_err(|_| MACH_RCV_BODY_ERROR)?;
    #[cfg(not(target_os = "macos"))]
    sendable(fd.as_raw_fd()).map_err(|_| MACH_RCV_BODY_ERROR)?;
    let sigpipe_suppressed = flags & SIGPIPE_SUPPRESSED != 0;
    #[cfg(not(target_os = "macos"))]
    crate::net::sockopt::set_sigpipe_suppression(fd.as_raw_fd(), sigpipe_suppressed);
    Ok(Arc::new(Fileport {
        identity,
        metadata: metadata(fd.as_raw_fd()),
        sigpipe_suppressed,
        #[cfg(not(target_os = "macos"))]
        fd,
        #[cfg(target_os = "macos")]
        port,
    }))
}

pub(crate) fn lookup(name: Name) -> Option<Arc<Fileport>> {
    space::with_right(name, |right| match right {
        space::Right::Fileport { fileport, .. } => {
            #[cfg(target_os = "macos")]
            if !fileport.port.belongs_here() {
                return None;
            }
            Some(fileport.clone())
        }
        _ => None,
    })
    .flatten()
}

fn fail(error: libc::c_int) -> libc::c_int {
    crate::errno::set(error);
    -1
}

/// `int fileport_makeport(int fd, fileport_t *port)`.
pub unsafe extern "C" fn fileport_makeport(fd: libc::c_int, out: *mut Name) -> libc::c_int {
    let fileport = match created(fd) {
        Ok(fileport) => fileport,
        Err(error) => return fail(error),
    };
    if out.is_null() {
        drop(fileport);
        return fail(libc::EFAULT);
    }
    let name = space::insert(space::Right::Fileport { fileport, refs: 1 });
    if unsafe { super::local::write(out as u64, &name.to_ne_bytes()) }.is_err() {
        space::mach_port_deallocate(space::TASK_SELF, name);
        return fail(libc::EFAULT);
    }
    0
}

/// `int fileport_makefd(fileport_t port)`.
pub extern "C" fn fileport_makefd(port: Name) -> libc::c_int {
    if port == MACH_PORT_NULL {
        return fail(libc::EINVAL);
    }
    let Some(fileport) = lookup(port) else {
        return fail(libc::EINVAL);
    };
    #[cfg(target_os = "macos")]
    let fd = fileport.materialize().inspect(|fd| {
        crate::net::sockopt::set_sigpipe_suppression(fd.as_raw_fd(), fileport.sigpipe_suppressed);
    });
    #[cfg(not(target_os = "macos"))]
    let fd = duplicate(fileport.fd());
    match fd {
        Ok(fd) => fd.into_raw_fd(),
        Err(error) => fail(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regular_file() -> OwnedFd {
        let path = std::env::temp_dir().join(format!(
            "rosemary-fileport-{}-{}",
            std::process::id(),
            super::super::wire::fresh_address(),
        ));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(path).unwrap();
        file.into()
    }

    #[test]
    fn copyout_coalesces_only_the_same_fileport_capability() {
        let first = regular_file();
        let identical = duplicate(first.as_raw_fd()).unwrap();
        let different_file = regular_file();
        let different_flags = duplicate(first.as_raw_fd()).unwrap();
        let identity = super::super::wire::fresh_address();
        let first = adopt(identity, first, 0).unwrap();
        let original = space::insert_fileport(first.clone()).unwrap();
        assert_eq!(space::insert_fileport(first.clone()), Ok(original));
        let duplicate = adopt(identity, identical, 0).unwrap();
        let comparison = first.same_capability(&duplicate);
        assert_ne!(comparison, Some(false));
        let copied = space::insert_fileport(duplicate).unwrap();
        assert_eq!(copied == original, comparison == Some(true));
        if copied != original {
            space::destroy(copied);
        }
        assert_eq!(
            space::insert_fileport(adopt(identity, different_file, 0).unwrap()),
            Err(MACH_RCV_BODY_ERROR),
        );
        assert_eq!(
            space::insert_fileport(adopt(identity, different_flags, SIGPIPE_SUPPRESSED).unwrap()),
            Err(MACH_RCV_BODY_ERROR),
        );
        space::destroy(original);
    }

    #[test]
    fn fileport_keeps_one_description_alive_and_makes_cloexec_fds() {
        let source = regular_file();
        assert_eq!(
            unsafe { libc::write(source.as_raw_fd(), b"abcdef".as_ptr().cast(), 6) },
            6
        );
        assert_eq!(
            unsafe { libc::lseek(source.as_raw_fd(), 0, libc::SEEK_SET) },
            0
        );

        let mut port = MACH_PORT_NULL;
        assert_eq!(
            unsafe { fileport_makeport(source.as_raw_fd(), &mut port) },
            0
        );
        drop(source);

        let first = fileport_makefd(port);
        let second = fileport_makefd(port);
        assert!(first >= 0 && second >= 0);
        assert_ne!(first, second);
        assert_ne!(
            unsafe { libc::fcntl(first, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        assert_ne!(
            unsafe { libc::fcntl(second, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );

        let mut bytes = [0u8; 2];
        assert_eq!(
            unsafe { libc::read(first, bytes.as_mut_ptr().cast(), 2) },
            2
        );
        assert_eq!(&bytes, b"ab");
        assert_eq!(
            unsafe { libc::read(second, bytes.as_mut_ptr().cast(), 2) },
            2
        );
        assert_eq!(&bytes, b"cd", "both descriptors share one offset");

        unsafe {
            crate::net::descriptor::close(first);
            crate::net::descriptor::close(second);
        }
        assert_eq!(space::mach_port_deallocate(space::TASK_SELF, port), 0);
        assert_eq!(fileport_makefd(port), -1);
        assert_eq!(crate::errno::get(), libc::EINVAL);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_native_fileport_belongs_to_its_creating_task_across_fork() {
        const CHILD: &str = "ROSEMARY_FILEPORT_FORK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "mach::fileport::tests::a_native_fileport_belongs_to_its_creating_task_across_fork", "--nocapture"])
                .env(CHILD, "1").status().unwrap();
            assert!(status.success());
            return;
        }
        let source = regular_file();
        let port = HostFileport::new(source.as_raw_fd()).unwrap();
        assert!(port.belongs_here());
        // The fork child only checks ownership, drops the inherited wrapper
        // and exits directly; it does not enter the runtime's port registry.
        let child = unsafe { libc::fork() };
        if child == 0 {
            let rejected =
                !port.belongs_here() && port.makefd().is_err_and(|err| err == libc::EINVAL);
            drop(port);
            unsafe { libc::_exit(if rejected { 0 } else { 1 }) };
        }
        assert!(child > 0);
        let mut status = 0;
        loop {
            let waited = unsafe { libc::waitpid(child, &mut status, 0) };
            if waited == child {
                break;
            }
            assert_eq!(crate::errno::get(), libc::EINTR);
        }
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 0);
        assert!(port.belongs_here());
        let copied = port
            .makefd()
            .expect("parent still owns the native send right");
        assert_ne!(
            unsafe { libc::fcntl(copied.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fileport_makeport_does_not_require_a_free_descriptor() {
        const CHILD: &str = "ROSEMARY_FILEPORT_RLIMIT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "mach::fileport::tests::fileport_makeport_does_not_require_a_free_descriptor",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(result.success());
            return;
        }
        let source = regular_file();
        let mut limit: libc::rlimit = unsafe { core::mem::zeroed() };
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
            0
        );
        limit.rlim_cur = limit.rlim_cur.min(64);
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
        let mut fillers = Vec::new();
        loop {
            match duplicate_fd(source.as_raw_fd()) {
                Ok(fd) => fillers.push(fd),
                Err(error) => {
                    assert_eq!(error, libc::EMFILE);
                    break;
                }
            }
        }
        assert!(!fillers.is_empty());
        let mut port = MACH_PORT_NULL;
        assert_eq!(
            unsafe { fileport_makeport(source.as_raw_fd(), &mut port) },
            0
        );
        assert_ne!(port, MACH_PORT_NULL);
        assert_eq!(fileport_makefd(port), -1);
        assert_eq!(crate::errno::get(), libc::EMFILE);
        drop(fillers.pop());
        let fd = fileport_makefd(port);
        assert!(fd >= 0);
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        assert_ne!(
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        assert_eq!(space::mach_port_deallocate(space::TASK_SELF, port), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn posix_shared_memory_can_round_trip_through_a_fileport() {
        let source = starnix::memory::object(4096).unwrap();
        let mut port = MACH_PORT_NULL;
        // SAFETY: both the source descriptor and output pointer are live.
        assert_eq!(
            unsafe { fileport_makeport(source.as_raw_fd(), &mut port) },
            0
        );
        let fileport = lookup(port).unwrap();
        assert_ne!(
            unsafe { libc::fcntl(fileport.materialize().unwrap().as_raw_fd(), libc::F_GETFD) }
                & libc::FD_CLOEXEC,
            0
        );
        let carried = fileport.materialize().unwrap();
        let adopted = adopt(fileport.identity, carried, fileport.wire_flags()).unwrap();
        let received_port = space::insert_fileport(adopted).unwrap();
        let fd = fileport_makefd(received_port);
        assert!(fd >= 0);
        // SAFETY: fileport_makefd returned a newly owned descriptor.
        let received = unsafe { OwnedFd::from_raw_fd(fd) };
        assert_ne!(
            unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );

        let map = |fd, prot| {
            // SAFETY: each fd refers to the same 4096-byte shared memory object.
            let map =
                unsafe { libc::mmap(core::ptr::null_mut(), 4096, prot, libc::MAP_SHARED, fd, 0) };
            assert_ne!(map, libc::MAP_FAILED);
            map
        };
        let original = map(source.as_raw_fd(), libc::PROT_READ | libc::PROT_WRITE);
        let copied = map(received.as_raw_fd(), libc::PROT_READ);
        // SAFETY: both mappings are live and their first bytes are accessible.
        unsafe {
            original.cast::<u8>().write(0x5a);
            assert_eq!(copied.cast::<u8>().read(), 0x5a);
            libc::munmap(original, 4096);
            libc::munmap(copied, 4096);
        }
        for name in [port, received_port] {
            assert_eq!(space::mach_port_deallocate(space::TASK_SELF, name), 0);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn distinct_unnamed_shared_memory_objects_do_not_compare_equal() {
        let first = starnix::memory::object(4096).unwrap();
        let second = starnix::memory::object(4096).unwrap();
        let first = created(first.as_raw_fd()).unwrap();
        let second = created(second.as_raw_fd()).unwrap();
        assert_eq!(first.same_capability(&first), Some(true));
        assert_ne!(first.same_capability(&second), Some(true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn kqueue_cannot_be_wrapped_in_a_fileport() {
        // SAFETY: kqueue takes no arguments and returns a new descriptor.
        let fd = unsafe { libc::kqueue() };
        assert!(fd >= 0);
        // SAFETY: the fd is newly owned.
        let queue = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut port = MACH_PORT_NULL;
        // SAFETY: both the queue descriptor and output pointer are live.
        assert_eq!(
            unsafe { fileport_makeport(queue.as_raw_fd(), &mut port) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EINVAL);
        assert_eq!(port, MACH_PORT_NULL);
    }

    #[test]
    fn fileport_validates_the_descriptor_before_copyout() {
        // SAFETY: null is a supported error path for the output pointer.
        assert_eq!(unsafe { fileport_makeport(-1, core::ptr::null_mut()) }, -1);
        assert_eq!(crate::errno::get(), libc::EBADF);

        let (reader, writer) = std::io::pipe().unwrap();
        // SAFETY: the writer is a live descriptor and null is checked.
        assert_eq!(
            unsafe { fileport_makeport(writer.as_raw_fd(), core::ptr::null_mut()) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EFAULT);
        drop(writer);

        // No HLE descriptor or transient native right should keep the write end
        // open. Allow time for the host to dispose of the native fileport.
        let fd = reader.as_raw_fd();
        let mut byte = 0u8;
        let mut ready = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is live and both passed buffers are writable.
        unsafe {
            assert_eq!(libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK), 0);
            assert_eq!(libc::poll(&raw mut ready, 1, 2000), 1);
            assert_eq!(libc::read(fd, (&raw mut byte).cast(), 1), 0);
        }
    }

    #[test]
    fn invalid_and_non_file_descriptors_are_refused_by_name() {
        let mut port = MACH_PORT_NULL;
        assert_eq!(unsafe { fileport_makeport(-1, &mut port) }, -1);
        assert_eq!(crate::errno::get(), libc::EBADF);
        #[cfg(target_os = "linux")]
        {
            let event = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
            assert!(event >= 0);
            assert_eq!(unsafe { fileport_makeport(event, &mut port) }, -1);
            assert_eq!(crate::errno::get(), libc::EINVAL);
            unsafe { libc::close(event) };
        }
    }
}
