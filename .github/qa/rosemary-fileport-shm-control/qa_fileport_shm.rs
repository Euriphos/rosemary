#![cfg(target_os = "macos")]

use darwin::mach::{fileport, space};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

fn probe(label: &str, fd: &OwnedFd) -> (i32, i32, libc::mode_t) {
    // All pointers and descriptors are local to this independent process.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        assert_eq!(libc::fstat(fd.as_raw_fd(), &mut st), 0);
        let mut port = 0;
        darwin::errno::set_guest(0);
        let rc = fileport::fileport_makeport(fd.as_raw_fd(), &mut port);
        let errno = *darwin::errno::guest_location();
        let kind = st.st_mode & libc::S_IFMT;
        println!("{label} type={kind:#o} makeport_rc={rc} errno={errno}");
        if rc == 0 {
            let duplicate = fileport::fileport_makefd(port);
            assert!(duplicate >= 0);
            let duplicate = OwnedFd::from_raw_fd(duplicate);
            let mut other: libc::stat = std::mem::zeroed();
            assert_eq!(libc::fstat(duplicate.as_raw_fd(), &mut other), 0);
            assert_eq!((other.st_mode, other.st_dev, other.st_ino), (st.st_mode, st.st_dev, st.st_ino));
            assert_eq!(space::mach_port_deallocate(space::TASK_SELF, port), 0);
            println!("{label} makefd_ok=yes same-object=yes");
        }
        (rc, errno, kind)
    }
}

#[test]
fn product_fileport_posix_shm_prefixed_control() {
    unsafe {
        let mut path = *b"/tmp/qa-rosemary-fileport.XXXXXX\0";
        let regular = libc::mkstemp(path.as_mut_ptr().cast());
        assert!(regular >= 0);
        let regular = OwnedFd::from_raw_fd(regular);
        assert_eq!(libc::unlink(path.as_ptr().cast()), 0);
        assert_eq!(probe("regular-file", &regular), (0, 0, libc::S_IFREG));

        let name = CString::new(format!("/rqa-rosemary-shm-{}", std::process::id())).unwrap();
        let shm = libc::shm_open(name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600);
        assert!(shm >= 0);
        let shm = OwnedFd::from_raw_fd(shm);
        assert_eq!(libc::shm_unlink(name.as_ptr()), 0);
        assert_eq!(libc::ftruncate(shm.as_raw_fd(), 4096), 0);
        assert_eq!(probe("unlinked-posix-shm", &shm), (-1, libc::EINVAL, 0));
    }
}
