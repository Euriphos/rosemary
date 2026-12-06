//! Fileports: Mach send rights that hold an open file description.

use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;

use super::kern::MACH_RCV_BODY_ERROR;
use super::space::{self, MACH_PORT_NULL, Name};

const SIGPIPE_SUPPRESSED: u32 = 1;

pub struct Fileport {
    pub(crate) identity: u64,
    fd: OwnedFd,
    sigpipe_suppressed: bool,
}

impl Fileport {
    pub(crate) fn fd(&self) -> libc::c_int {
        self.fd.as_raw_fd()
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
        let _host = crate::syscall::ScopedHostSyscallContext::new();
        #[cfg(target_os = "linux")]
        {
            /// Linux uapi `F_LINUX_SPECIFIC_BASE + 3`.
            const F_DUPFD_QUERY: libc::c_int = 1027;
            // SAFETY: both fileports own live descriptors.
            let same = unsafe { libc::fcntl(self.fd(), F_DUPFD_QUERY, other.fd()) };
            if same >= 0 {
                return Some(same == 1);
            }
        }

        // FIXME (ACCURACY): older hosts cannot distinguish separate opens of one inode.
        let identity = |fd| {
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            (flags >= 0 && unsafe { libc::fstat(fd, &mut stat) } == 0).then_some((
                stat.st_dev,
                stat.st_ino,
                flags & libc::O_ACCMODE,
            ))
        };
        let Some((first, second)) = identity(self.fd()).zip(identity(other.fd())) else {
            return Some(false);
        };
        // XNU can report zero inode numbers for distinct POSIX shm objects.
        // Equal metadata then gives no evidence that the fileports match.
        if cfg!(target_os = "macos") && first == second && first.1 == 0 {
            return None;
        }
        Some(first == second)
    }
}

impl Drop for Fileport {
    fn drop(&mut self) {
        crate::net::sockopt::forget(self.fd());
    }
}

#[cfg(target_os = "macos")]
fn with_host_fileport<T>(
    fd: libc::c_int,
    use_port: impl FnOnce(libc::mach_port_t) -> Result<T, libc::c_int>,
) -> Result<T, libc::c_int> {
    unsafe extern "C" {
        #[link_name = "fileport_makeport"]
        fn host_fileport_makeport(fd: libc::c_int, out: *mut libc::mach_port_t) -> libc::c_int;
        #[link_name = "mach_port_deallocate"]
        fn host_mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::c_int;
        #[link_name = "mach_task_self_"]
        static HOST_MACH_TASK_SELF: libc::mach_port_t;
    }

    // XNU checks the caller's descriptor guards, file type and confinement.
    // POSIX shared memory can pass even when fstat has no file-type bits.
    let _host = crate::syscall::ScopedHostSyscallContext::new();
    let mut port = 0;
    // SAFETY: the kernel validates fd and writes only to the live local.
    if unsafe { host_fileport_makeport(fd, &mut port) } != 0 {
        return Err(crate::errno::get());
    }
    let result = use_port(port);
    let _errno = crate::errno::Held::now();
    // SAFETY: the host call created a send right in the current host task.
    unsafe { host_mach_port_deallocate(HOST_MACH_TASK_SELF, port) };
    result
}

#[cfg(target_os = "macos")]
fn sendable(fd: libc::c_int) -> Result<(), libc::c_int> {
    with_host_fileport(fd, |_| Ok(()))
}

#[cfg(target_os = "macos")]
fn copy_accepted_file(fd: libc::c_int) -> Result<OwnedFd, libc::c_int> {
    unsafe extern "C" {
        #[link_name = "fileport_makefd"]
        fn host_fileport_makefd(port: libc::mach_port_t) -> libc::c_int;
    }

    with_host_fileport(fd, |port| {
        // SAFETY: the live send right refers to the accepted file description.
        // XNU installs the returned descriptor with FP_CLOEXEC.
        let copied = unsafe { host_fileport_makefd(port) };
        if copied < 0 {
            return Err(match crate::errno::get() {
                libc::EMFILE | libc::ENFILE | libc::ENOMEM => libc::EAGAIN,
                error => error,
            });
        }
        // SAFETY: the kernel returned a new descriptor owned by this process.
        Ok(unsafe { OwnedFd::from_raw_fd(copied) })
    })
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

fn duplicate_fd(fd: libc::c_int) -> Result<OwnedFd, libc::c_int> {
    let copied = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if copied < 0 {
        return Err(crate::errno::get());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(copied) })
}

fn duplicate(fd: libc::c_int) -> Result<OwnedFd, libc::c_int> {
    let file = duplicate_fd(fd)?;
    crate::net::sockopt::inherit(fd, file.as_raw_fd());
    Ok(file)
}

fn created(fd: libc::c_int) -> Result<Arc<Fileport>, libc::c_int> {
    #[cfg(target_os = "macos")]
    let file = copy_accepted_file(fd)?;
    #[cfg(not(target_os = "macos"))]
    let file = {
        sendable(fd)?;
        duplicate_fd(fd).map_err(|error| match error {
            libc::EBADF | libc::EINVAL => error,
            _ => libc::EAGAIN,
        })?
    };
    crate::net::sockopt::inherit(fd, file.as_raw_fd());
    Ok(Arc::new(Fileport {
        identity: super::wire::fresh_address(),
        sigpipe_suppressed: crate::net::sockopt::suppresses_sigpipe(file.as_raw_fd()),
        fd: file,
    }))
}

pub(crate) fn adopt(identity: u64, fd: OwnedFd, flags: u32) -> Result<Arc<Fileport>, i32> {
    let _errno = crate::errno::Held::now();
    if identity == 0 || flags & !SIGPIPE_SUPPRESSED != 0 || sendable(fd.as_raw_fd()).is_err() {
        return Err(MACH_RCV_BODY_ERROR);
    }
    let sigpipe_suppressed = flags & SIGPIPE_SUPPRESSED != 0;
    crate::net::sockopt::set_sigpipe_suppression(fd.as_raw_fd(), sigpipe_suppressed);
    Ok(Arc::new(Fileport {
        identity,
        fd,
        sigpipe_suppressed,
    }))
}

pub(crate) fn lookup(name: Name) -> Option<Arc<Fileport>> {
    space::with_right(name, |right| match right {
        space::Right::Fileport { fileport, .. } => Some(fileport.clone()),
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
    match duplicate(fileport.fd()) {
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
        let original = space::insert_fileport(adopt(identity, first, 0).unwrap()).unwrap();
        assert_eq!(
            space::insert_fileport(adopt(identity, identical, 0).unwrap()),
            Ok(original)
        );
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
            unsafe { libc::fcntl(fileport.fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        let carried = duplicate(fileport.fd()).unwrap();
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
