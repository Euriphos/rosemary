use super::*;
use crate::mach::{kern::*, msg, space};

struct QueueFd(c_int);
impl QueueFd {
    fn new() -> Self {
        let fd = kqueue();
        assert!(fd >= 0);
        Self(fd)
    }
}
impl Drop for QueueFd {
    fn drop(&mut self) {
        unsafe { crate::net::descriptor::close(self.0) };
    }
}

fn receive_port() -> Name {
    let mut port = 0;
    assert_eq!(
        unsafe { space::mach_port_allocate(space::TASK_SELF, space::RIGHT_RECEIVE, &mut port) },
        KERN_SUCCESS
    );
    assert_eq!(
        space::mach_port_insert_right(space::TASK_SELF, port, port, msg::MAKE_SEND),
        KERN_SUCCESS
    );
    port
}

fn empty_port_set() -> Name {
    let mut set = 0;
    assert_eq!(
        unsafe { space::mach_port_allocate(space::TASK_SELF, space::RIGHT_PORT_SET, &mut set) },
        KERN_SUCCESS
    );
    set
}

fn change_notes(queue: c_int, notes: &[Kevent64]) {
    assert_eq!(
        unsafe {
            kevent64(
                queue,
                notes.as_ptr(),
                notes.len() as c_int,
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
            )
        },
        0
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
fn wait_until_changed(queue: c_int, classic: bool, change: impl FnOnce()) -> Kevent64 {
    use std::sync::mpsc;
    use std::time::Duration;

    let (entered, waiting) = mpsc::channel();
    let (done, completed) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let timeout = libc::timespec {
            tv_sec: 5,
            tv_nsec: 0,
        };
        entered.send(()).unwrap();
        let (count, event) = if classic {
            let mut event = Kevent::default();
            let count = unsafe { kevent(queue, std::ptr::null(), 0, &mut event, 1, &timeout) };
            (count, widen(&event))
        } else {
            let mut event = Kevent64::default();
            let count = unsafe { kevent64(queue, std::ptr::null(), 0, &mut event, 1, 0, &timeout) };
            (count, event)
        };
        done.send((count, event)).unwrap();
    });
    waiting.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(
        completed.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    change();
    let (count, event) = completed
        .recv_timeout(Duration::from_secs(2))
        .expect("set change wakes a sleeping kevent");
    waiter.join().unwrap();
    assert_eq!(count, 1);
    event
}

fn send(port: Name, id: u32, payload: &[u8]) {
    let mut bytes = vec![0u8; 24 + payload.len()];
    for (offset, value) in [
        (0, msg::COPY_SEND),
        (4, bytes.len() as u32),
        (8, port),
        (20, id),
    ] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes[24..].copy_from_slice(payload);
    assert_eq!(
        unsafe { msg::mach_msg(bytes.as_mut_ptr().cast(), 1, bytes.len() as u32, 0, 0, 0, 0) },
        MACH_MSG_SUCCESS
    );
}

fn register(queue: c_int, port: Name, buffer: &mut [u8], options: u32) -> Kevent64 {
    let change = Kevent64 {
        ident: u64::from(port),
        filter: EVFILT_MACHPORT,
        flags: EV_ADD,
        fflags: options,
        udata: 0x0123_4567_89ab_cdef,
        ext: [buffer.as_mut_ptr() as u64, buffer.len() as u64],
        ..Kevent64::default()
    };
    assert_eq!(
        unsafe {
            kevent64(
                queue,
                &change,
                1,
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
            )
        },
        0
    );
    change
}

fn poll(queue: c_int, event: &mut Kevent64) -> c_int {
    unsafe {
        kevent64(
            queue,
            std::ptr::null(),
            0,
            event,
            1,
            KEVENT_FLAG_IMMEDIATE,
            std::ptr::null(),
        )
    }
}

#[test]
fn native_layout_receipts_and_error_only_collection_preserve_ready_events() {
    assert_eq!(size_of::<Kevent64>(), 48);
    assert_eq!(align_of::<Kevent64>(), 8);
    assert_eq!(std::mem::offset_of!(Kevent64, ext), 32);
    let queue = QueueFd::new();
    let change = Kevent64 {
        ident: 42,
        filter: EVFILT_USER,
        flags: EV_ADD | EV_RECEIPT,
        data: -7,
        udata: 0xfedc_ba98_7654_3210,
        ext: [11, 22],
        ..Kevent64::default()
    };
    let mut got = Kevent64::default();
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                &change,
                1,
                &mut got,
                1,
                KEVENT_FLAG_ERROR_EVENTS,
                std::ptr::null(),
            )
        },
        1
    );
    assert_eq!(got.flags, EV_ADD | EV_RECEIPT | EV_ERROR);
    assert_eq!(got.data, 0);
    assert_eq!(got.udata, change.udata);
    assert_eq!(got.ext, [11, 22]);
    let trigger = Kevent64 {
        flags: 0,
        fflags: NOTE_TRIGGER,
        ..change
    };
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                &trigger,
                1,
                &mut got,
                1,
                KEVENT_FLAG_ERROR_EVENTS,
                std::ptr::null(),
            )
        },
        0
    );
    assert_eq!(poll(queue.0, &mut got), 1);
    assert_eq!(got.ident, 42);
    assert_eq!(got.udata, change.udata);
    assert_eq!(got.ext, [11, 22]);
}

#[test]
fn legacy_and_extended_calls_cannot_share_a_queue() {
    let queue = QueueFd::new();
    assert_eq!(
        unsafe {
            kevent(
                queue.0,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        },
        0
    );
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
            )
        },
        -1
    );
    assert_eq!(crate::errno::get(), libc::EINVAL);
    let queue = QueueFd::new();
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
            )
        },
        0
    );
    assert_eq!(
        unsafe {
            kevent(
                queue.0,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        },
        -1
    );
    assert_eq!(crate::errno::get(), libc::EINVAL);
}

#[test]
fn a_mach_event_receives_the_message_and_reports_native_metadata() {
    let queue = QueueFd::new();
    let port = receive_port();
    let mut buffer = [0xcc; 32];
    let change = register(queue.0, port, &mut buffer, MACH_RCV_MSG);
    send(port, 1234, &[]);
    let mut got = Kevent64::default();
    assert_eq!(poll(queue.0, &mut got), 1);
    assert_eq!(got.ident, u64::from(port));
    assert_eq!(got.flags, EV_ADD);
    assert_eq!(got.udata, change.udata);
    assert_eq!(got.fflags, MACH_MSG_SUCCESS as u32);
    assert_eq!(got.data, 0);
    assert_eq!(got.ext, [change.ext[0], 32]);
    assert_eq!(u32::from_le_bytes(buffer[4..8].try_into().unwrap()), 24);
    assert_eq!(
        (u32::from_le_bytes(buffer[0..4].try_into().unwrap()) >> 8) & 0x1f,
        msg::MOVE_SEND
    );
    assert_eq!(u32::from_le_bytes(buffer[20..24].try_into().unwrap()), 1234);
    assert_eq!(&buffer[24..32], &[0, 0, 0, 0, 8, 0, 0, 0]);
    assert_eq!(poll(queue.0, &mut got), 0);
    space::destroy(port);
}

#[cfg(any(target_os = "freebsd", target_os = "linux", target_os = "macos"))]
#[test]
fn a_mach_edge_stays_pending_for_udata_specific_watchers_beyond_capacity() {
    let queue = QueueFd::new();
    let port = receive_port();
    for udata in [7, 42] {
        let change = Kevent64 {
            ident: u64::from(port),
            filter: EVFILT_MACHPORT,
            flags: EV_ADD | EV_CLEAR | EV_UDATA_SPECIFIC,
            udata,
            ..Kevent64::default()
        };
        assert_eq!(
            unsafe {
                kevent64(
                    queue.0,
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    0,
                    std::ptr::null(),
                )
            },
            0
        );
    }
    send(port, 101, &[]);
    let mut event = Kevent64::default();
    let mut ids = Vec::new();
    for _ in 0..2 {
        assert_eq!(poll(queue.0, &mut event), 1);
        assert_eq!(event.data, i64::from(port));
        ids.push(event.udata);
    }
    ids.sort_unstable();
    assert_eq!(ids, [7, 42]);
    assert_eq!(poll(queue.0, &mut event), 0);
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, port),
        KERN_SUCCESS
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_receive_right_lost_during_watch_refresh_does_not_hide_other_events() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    for move_right in [false, true] {
        let queue = QueueFd::new();
        let retired = receive_port();
        let live = receive_port();
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let [reader, writer] = pipe.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        let changes = [
            Kevent64 {
                ident: u64::from(retired),
                filter: EVFILT_MACHPORT,
                flags: EV_ADD | EV_CLEAR,
                udata: 42,
                ..Kevent64::default()
            },
            Kevent64 {
                ident: u64::from(live),
                filter: EVFILT_MACHPORT,
                flags: EV_ADD | EV_CLEAR,
                ..Kevent64::default()
            },
            Kevent64 {
                ident: reader.as_raw_fd() as u64,
                filter: EVFILT_READ,
                flags: EV_ADD,
                ..Kevent64::default()
            },
        ];
        assert_eq!(
            unsafe {
                kevent64(
                    queue.0,
                    changes.as_ptr(),
                    changes.len() as c_int,
                    std::ptr::null_mut(),
                    0,
                    0,
                    std::ptr::null(),
                )
            },
            0
        );
        let qstate = queue_of(queue.0).unwrap();
        {
            let mut locked = qstate.lock().unwrap();
            let state = &mut *locked;
            let wanted = edge_port_watches(&state.registrations, &state.mach_ports);
            let stale_fd = space::receiver(retired).unwrap().fd();
            let moved_owner = if move_right {
                Some(space::move_receive(retired).unwrap())
            } else {
                assert_eq!(
                    space::mach_port_destroy(space::TASK_SELF, retired),
                    KERN_SUCCESS
                );
                None
            };
            assert_eq!(
                wanted[&stale_fd].prepare_poll().unwrap_err().raw_os_error(),
                Some(libc::ESTALE)
            );
            update_port_watches(&mut state.port_watch, &*state.backend, wanted).unwrap();
            assert_eq!(state.port_watch.len(), 1);
            assert!(!state.port_watch.contains_key(&stale_fd));
            drop(moved_owner);
        }
        assert_eq!(
            unsafe { libc::write(writer.as_raw_fd(), b"a".as_ptr().cast(), 1) },
            1
        );
        send(live, 10, &[]);
        let mut events = [Kevent64::default(); 3];
        assert_eq!(
            unsafe {
                kevent64(
                    queue.0,
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as c_int,
                    KEVENT_FLAG_IMMEDIATE,
                    std::ptr::null(),
                )
            },
            3
        );
        assert!(events.iter().any(|event| event.filter == EVFILT_READ
            && event.ident == reader.as_raw_fd() as u64
            && event.data == 1));
        assert!(events.iter().any(|event| event.filter == EVFILT_MACHPORT
            && event.ident == u64::from(live)
            && event.data == i64::from(live)));
        let terminal = events
            .iter()
            .find(|event| event.filter == EVFILT_MACHPORT && event.ident == u64::from(retired))
            .unwrap();
        assert_eq!(terminal.flags, EV_ADD | EV_CLEAR | EV_EOF | EV_ONESHOT);
        assert_eq!((terminal.data, terminal.fflags, terminal.udata), (0, 0, 42));
        let mut byte = 0u8;
        assert_eq!(
            unsafe { libc::read(reader.as_raw_fd(), (&raw mut byte).cast(), 1) },
            1
        );
        let mut event = Kevent64::default();
        assert_eq!(poll(queue.0, &mut event), 0);
        if move_right {
            assert_eq!(
                space::mach_port_deallocate(space::TASK_SELF, retired),
                KERN_SUCCESS
            );
        }
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, live),
            KERN_SUCCESS
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_sleeping_mach_wait_receives_one_vanished_event_and_an_explicit_delete_ack() {
    for readiness_flags in [0, EV_CLEAR] {
        let queue = QueueFd::new();
        let port = receive_port();
        let mut change = Kevent64 {
            ident: u64::from(port),
            filter: EVFILT_MACHPORT,
            flags: EV_ADD | EV_DISPATCH2 | EV_VANISHED | readiness_flags,
            udata: 7,
            ext: [42, 13],
            ..Kevent64::default()
        };
        let mut event = Kevent64::default();
        assert_eq!(
            unsafe {
                kevent64(
                    queue.0,
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    0,
                    std::ptr::null(),
                )
            },
            0
        );
        let kq = queue.0;
        let (entered, wait_started) = std::sync::mpsc::channel();
        let (done, completed) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let timeout = libc::timespec {
                tv_sec: 2,
                tv_nsec: 0,
            };
            let mut event = Kevent64::default();
            entered.send(()).unwrap();
            let result = unsafe { kevent64(kq, std::ptr::null(), 0, &mut event, 1, 0, &timeout) };
            done.send((result, event)).unwrap();
        });
        use std::time::Duration;
        wait_started.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(
            completed.recv_timeout(Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        let owner = space::move_receive(port).unwrap();
        let (count, vanished) = completed.recv_timeout(Duration::from_secs(1)).unwrap();
        waiter.join().unwrap();
        assert_eq!(count, 1);
        assert_eq!(vanished.flags, EV_VANISHED | EV_ONESHOT | EV_DISPATCH2);
        assert_eq!((vanished.ident, vanished.udata), (u64::from(port), 7));
        assert_eq!(
            (vanished.data, vanished.fflags, vanished.ext),
            (0, 0, [0; 2])
        );
        assert_eq!(poll(queue.0, &mut event), 0);
        change.flags = EV_ENABLE | EV_UDATA_SPECIFIC;
        assert_eq!(
            unsafe {
                kevent64(
                    queue.0,
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    0,
                    std::ptr::null(),
                )
            },
            0
        );
        assert_eq!(poll(queue.0, &mut event), 1);
        assert_eq!(event.flags, EV_DELETE | EV_ONESHOT | EV_DISPATCH2);
        assert_eq!((event.data, event.fflags, event.ext), (0, 0, [0; 2]));
        assert_eq!(poll(queue.0, &mut event), 0);
        drop(owner);
        assert_eq!(
            space::mach_port_deallocate(space::TASK_SELF, port),
            KERN_SUCCESS
        );
    }
}

#[test]
fn reacquiring_the_same_port_name_does_not_revive_an_old_receive_note() {
    let queue = QueueFd::new();
    let port = receive_port();
    let change = Kevent64 {
        ident: u64::from(port),
        filter: EVFILT_MACHPORT,
        flags: EV_ADD,
        ..Kevent64::default()
    };
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                &change,
                1,
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
            )
        },
        0
    );
    let old_owner = space::move_receive(port).unwrap();
    assert_eq!(space::insert_receive(old_owner), port);
    send(port, 31, &[]);
    let mut event = Kevent64::default();
    assert_eq!(poll(queue.0, &mut event), 1);
    assert_eq!((event.flags, event.data), (EV_ADD | EV_EOF | EV_ONESHOT, 0));
    assert_eq!(poll(queue.0, &mut event), 0);
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                &change,
                1,
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
            )
        },
        0
    );
    assert_eq!(poll(queue.0, &mut event), 1);
    assert_eq!((event.flags, event.data), (EV_ADD, i64::from(port)));
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, port),
        KERN_SUCCESS
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
#[test]
fn destroying_an_empty_set_wakes_both_mach_notes_and_keeps_other_events_working() {
    for edge in [0, EV_CLEAR] {
        for mod_refs in [false, true] {
            let queue = QueueFd::new();
            let set = empty_port_set();
            let live = receive_port();
            let legacy = Kevent64 {
                ident: u64::from(set),
                filter: EVFILT_MACHPORT,
                flags: EV_ADD | edge,
                udata: 10,
                ..Kevent64::default()
            };
            let mut modern = Kevent64 {
                ident: u64::from(set),
                filter: EVFILT_MACHPORT,
                flags: EV_ADD | EV_DISPATCH2 | EV_VANISHED | edge,
                udata: 20,
                ..Kevent64::default()
            };
            let live_note = Kevent64 {
                ident: u64::from(live),
                filter: EVFILT_MACHPORT,
                flags: EV_ADD | edge,
                ..Kevent64::default()
            };
            change_notes(queue.0, &[legacy, modern, live_note]);
            let first = wait_until_changed(queue.0, false, || {
                let kr = if mod_refs {
                    space::mach_port_mod_refs(space::TASK_SELF, set, space::RIGHT_PORT_SET, -1)
                } else {
                    space::mach_port_destroy(space::TASK_SELF, set)
                };
                assert_eq!(kr, KERN_SUCCESS);
            });
            let mut second = Kevent64::default();
            assert_eq!(poll(queue.0, &mut second), 1);
            for event in [first, second] {
                assert_eq!(
                    (event.ident, event.filter, event.data, event.fflags),
                    (u64::from(set), EVFILT_MACHPORT, 0, 0)
                );
                match event.udata {
                    10 => assert_eq!(event.flags, EV_ADD | EV_EOF | EV_ONESHOT | edge),
                    20 => assert_eq!(event.flags, EV_VANISHED | EV_DISPATCH2 | EV_ONESHOT),
                    value => panic!("unexpected note {value}"),
                }
            }
            assert_ne!(first.udata, second.udata);
            assert_eq!(poll(queue.0, &mut second), 0);

            send(live, 11, &[]);
            assert_eq!(poll(queue.0, &mut second), 1);
            assert_eq!(
                (second.ident, second.data),
                (u64::from(live), i64::from(live))
            );
            change_notes(
                queue.0,
                &[Kevent64 {
                    flags: EV_DELETE,
                    ..live_note
                }],
            );

            // XNU requires an explicit EV_ENABLE to activate a deferred-delete
            // or vanished note. EV_ADD alone leaves this disabled note alone.
            modern.flags = EV_ADD | EV_UDATA_SPECIFIC;
            change_notes(queue.0, &[modern]);
            assert_eq!(poll(queue.0, &mut second), 0);
            modern.flags = EV_ENABLE | EV_UDATA_SPECIFIC;
            change_notes(queue.0, &[modern]);
            assert_eq!(poll(queue.0, &mut second), 1);
            assert_eq!(
                (second.flags, second.udata),
                (EV_DELETE | EV_DISPATCH2 | EV_ONESHOT, 20)
            );
            assert_eq!(poll(queue.0, &mut second), 0);
            assert_eq!(
                space::mach_port_destroy(space::TASK_SELF, live),
                KERN_SUCCESS
            );
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
#[test]
fn adding_an_already_ready_member_wakes_a_port_set_wait() {
    for edge in [0, EV_CLEAR] {
        let queue = QueueFd::new();
        let set = empty_port_set();
        let port = receive_port();
        send(port, 24, &[]);
        let note = Kevent64 {
            ident: u64::from(set),
            filter: EVFILT_MACHPORT,
            flags: EV_ADD | edge,
            ..Kevent64::default()
        };
        change_notes(queue.0, &[note]);
        for _ in 0..2 {
            let event = wait_until_changed(queue.0, false, || {
                assert_eq!(
                    space::mach_port_insert_member(space::TASK_SELF, port, set),
                    KERN_SUCCESS
                );
            });
            assert_eq!((event.ident, event.data), (u64::from(set), i64::from(port)));
            assert_eq!(
                space::mach_port_move_member(space::TASK_SELF, port, space::MACH_PORT_NULL),
                KERN_SUCCESS
            );
            assert_eq!(poll(queue.0, &mut Kevent64::default()), 0);
        }
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, set),
            KERN_SUCCESS
        );
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, port),
            KERN_SUCCESS
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
#[test]
fn classic_kevent_wakes_when_an_empty_set_is_destroyed() {
    let queue = QueueFd::new();
    let set = empty_port_set();
    let note = Kevent {
        ident: set as usize,
        filter: EVFILT_MACHPORT,
        flags: EV_ADD | EV_CLEAR,
        ..Kevent::default()
    };
    assert_eq!(
        unsafe { kevent(queue.0, &note, 1, std::ptr::null_mut(), 0, std::ptr::null()) },
        0
    );
    let event = wait_until_changed(queue.0, true, || {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, set),
            KERN_SUCCESS
        );
    });
    assert_eq!(
        (event.ident, event.flags, event.data),
        (u64::from(set), EV_ADD | EV_EOF | EV_ONESHOT | EV_CLEAR, 0)
    );
    let mut other = Kevent::default();
    let timeout = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { kevent(queue.0, std::ptr::null(), 0, &mut other, 1, &timeout) },
        0
    );
}

#[test]
fn a_disabled_vanished_set_note_needs_explicit_enable() {
    let queue = QueueFd::new();
    let set = empty_port_set();
    let mut note = Kevent64 {
        ident: u64::from(set),
        filter: EVFILT_MACHPORT,
        flags: EV_ADD | EV_DISABLE | EV_DISPATCH2 | EV_VANISHED,
        udata: 29,
        ..Kevent64::default()
    };
    change_notes(queue.0, &[note]);
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, set),
        KERN_SUCCESS
    );
    note.flags = EV_ADD | EV_UDATA_SPECIFIC;
    change_notes(queue.0, &[note]);
    let mut event = Kevent64::default();
    assert_eq!(poll(queue.0, &mut event), 0);
    note.flags = EV_ENABLE | EV_UDATA_SPECIFIC;
    change_notes(queue.0, &[note]);
    assert_eq!(poll(queue.0, &mut event), 1);
    assert_eq!(
        (event.flags, event.udata),
        (EV_VANISHED | EV_DISPATCH2 | EV_ONESHOT, 29)
    );
    assert_eq!(poll(queue.0, &mut event), 0);
}

#[test]
fn a_mach_registration_receipt_and_delivery_echo_their_own_flags() {
    let queue = QueueFd::new();
    let port = receive_port();
    let note = Kevent64 {
        ident: u64::from(port),
        filter: EVFILT_MACHPORT,
        flags: EV_ADD | EV_RECEIPT,
        udata: 15,
        ..Kevent64::default()
    };
    let mut event = Kevent64::default();
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                &note,
                1,
                &mut event,
                1,
                KEVENT_FLAG_IMMEDIATE,
                std::ptr::null(),
            )
        },
        1
    );
    assert_eq!(
        (event.flags, event.data, event.udata),
        (EV_ADD | EV_RECEIPT | EV_ERROR, 0, 15)
    );
    send(port, 37, &[]);
    assert_eq!(poll(queue.0, &mut event), 1);
    assert_eq!((event.flags, event.udata), (EV_ADD | EV_RECEIPT, 15));
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, port),
        KERN_SUCCESS
    );
    assert_eq!(poll(queue.0, &mut event), 1);
    assert_eq!(
        (event.flags, event.data),
        (EV_ADD | EV_RECEIPT | EV_EOF | EV_ONESHOT, 0)
    );
    assert_eq!(poll(queue.0, &mut event), 0);
}

#[test]
fn dispatch2_mach_notes_distinguish_legacy_eof_from_vanished_and_delete() {
    for (request, terminal) in [
        (0, EV_ADD | EV_DISPATCH2 | EV_ONESHOT | EV_EOF),
        (EV_VANISHED, EV_DISPATCH2 | EV_ONESHOT | EV_VANISHED),
    ] {
        let queue = QueueFd::new();
        let port = receive_port();
        let mut note = Kevent64 {
            ident: u64::from(port),
            filter: EVFILT_MACHPORT,
            flags: EV_ADD | EV_DISPATCH2 | request,
            udata: 23,
            ..Kevent64::default()
        };
        change_notes(queue.0, &[note]);
        send(port, 39, &[]);
        let mut event = Kevent64::default();
        assert_eq!(poll(queue.0, &mut event), 1);
        assert_eq!((event.flags, event.udata), (EV_ADD | EV_DISPATCH2, 23));
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, port),
            KERN_SUCCESS
        );
        assert_eq!(poll(queue.0, &mut event), 0);
        note.flags = EV_ENABLE | EV_UDATA_SPECIFIC;
        change_notes(queue.0, &[note]);
        assert_eq!(poll(queue.0, &mut event), 1);
        assert_eq!((event.flags, event.udata), (terminal, 23));
        assert_eq!(poll(queue.0, &mut event), 0);
        change_notes(queue.0, &[note]);
        assert_eq!(poll(queue.0, &mut event), 1);
        assert_eq!(
            (event.flags, event.udata),
            (EV_DELETE | EV_DISPATCH2 | EV_ONESHOT, 23)
        );
        assert_eq!(poll(queue.0, &mut event), 0);
    }
}

#[test]
fn touching_an_existing_mach_note_keeps_its_original_flags_and_requires_explicit_enable() {
    let queue = QueueFd::new();
    let port = receive_port();
    let note = Kevent64 {
        ident: u64::from(port),
        filter: EVFILT_MACHPORT,
        flags: EV_ADD | EV_DISABLE,
        udata: 17,
        ..Kevent64::default()
    };
    change_notes(queue.0, &[note]);
    send(port, 38, &[]);
    change_notes(
        queue.0,
        &[Kevent64 {
            flags: EV_ADD | EV_ONESHOT,
            udata: 18,
            ..note
        }],
    );
    let mut event = Kevent64::default();
    assert_eq!(poll(queue.0, &mut event), 0);
    change_notes(
        queue.0,
        &[Kevent64 {
            flags: EV_ENABLE,
            udata: 19,
            ..note
        }],
    );
    assert_eq!(poll(queue.0, &mut event), 1);
    assert_eq!((event.flags, event.udata), (EV_ADD | EV_DISABLE, 19));
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, port),
        KERN_SUCCESS
    );
    assert_eq!(poll(queue.0, &mut event), 1);
    assert_eq!(
        (event.flags, event.data),
        (EV_ADD | EV_DISABLE | EV_EOF | EV_ONESHOT, 0)
    );
    assert_eq!(poll(queue.0, &mut event), 0);
}

#[test]
fn a_large_receive_reports_size_without_overwriting_the_buffer_then_retries() {
    let queue = QueueFd::new();
    let port = receive_port();
    let mut buffer = [0xa5; 32];
    let mut change = register(
        queue.0,
        port,
        &mut buffer,
        MACH_RCV_MSG | MACH_RCV_LARGE | MACH_RCV_LARGE_IDENTITY,
    );
    let payload = [42u8; 16];
    send(port, 5678, &payload);
    let mut got = Kevent64::default();
    assert_eq!(poll(queue.0, &mut got), 1);
    assert_eq!(got.fflags, MACH_RCV_TOO_LARGE as u32);
    assert_eq!(got.data, i64::from(port));
    assert_eq!(got.ext[1], 40);
    assert_eq!(buffer, [0xa5; 32]);
    let mut larger = [0u8; 64];
    change.flags = EV_ENABLE;
    change.ext = [larger.as_mut_ptr() as u64, larger.len() as u64];
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                &change,
                1,
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
            )
        },
        0
    );
    assert_eq!(poll(queue.0, &mut got), 1);
    assert_eq!(got.fflags, MACH_MSG_SUCCESS as u32);
    assert_eq!(got.data, 0);
    assert_eq!(got.ext[1], 48);
    assert_eq!(&larger[24..40], &payload);
    assert_eq!(poll(queue.0, &mut got), 0);
    space::destroy(port);
}

#[test]
fn a_destructive_too_small_receive_copies_the_minimal_header_and_trailer() {
    let queue = QueueFd::new();
    let port = receive_port();
    let mut buffer = [0xa5; 32];
    register(queue.0, port, &mut buffer, MACH_RCV_MSG);
    send(port, 7777, &[42; 16]);
    let mut got = Kevent64::default();
    assert_eq!(poll(queue.0, &mut got), 1);
    assert_eq!(got.fflags, MACH_RCV_TOO_LARGE as u32);
    assert_eq!(got.data, 0);
    assert_eq!(got.ext[1], 32);
    assert_eq!(u32::from_le_bytes(buffer[4..8].try_into().unwrap()), 24);
    assert_eq!(u32::from_le_bytes(buffer[20..24].try_into().unwrap()), 7777);
    assert_eq!(&buffer[24..32], &[0, 0, 0, 0, 8, 0, 0, 0]);
    assert_eq!(poll(queue.0, &mut got), 0);
    space::destroy(port);
}

#[test]
fn an_unusable_linear_buffer_reports_invalid_data_and_consumes_the_message() {
    let queue = QueueFd::new();
    let port = receive_port();
    let mut buffer = [0xa5; 16];
    let mut change = register(queue.0, port, &mut buffer, MACH_RCV_MSG);
    send(port, 10, &[]);
    let mut got = Kevent64::default();
    assert_eq!(poll(queue.0, &mut got), 1);
    assert_eq!(got.fflags, MACH_RCV_INVALID_DATA as u32);
    assert_eq!(got.ext[1], 0);
    assert_eq!(buffer, [0xa5; 16]);
    change.ext = [0, 32];
    change.flags = EV_ENABLE;
    assert_eq!(
        unsafe {
            kevent64(
                queue.0,
                &change,
                1,
                std::ptr::null_mut(),
                0,
                0,
                std::ptr::null(),
            )
        },
        0
    );
    send(port, 11, &[]);
    assert_eq!(poll(queue.0, &mut got), 1);
    assert_eq!(got.fflags, MACH_RCV_INVALID_DATA as u32);
    assert_eq!(got.ext[1], 0);
    assert_eq!(poll(queue.0, &mut got), 0);
    space::destroy(port);
}

#[test]
fn a_disabled_legacy_mach_note_can_be_touched_after_destruction() {
    for (port, initial_ext) in [(receive_port(), [42, 64]), (empty_port_set(), [53, 96])] {
        let queue = QueueFd::new();
        let note = Kevent64 {
            ident: u64::from(port),
            filter: EVFILT_MACHPORT,
            flags: EV_ADD | EV_DISABLE,
            fflags: MACH_RCV_MSG,
            udata: 17,
            ext: initial_ext,
            ..Kevent64::default()
        };
        change_notes(queue.0, &[note]);
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, port),
            KERN_SUCCESS
        );
        let mut event = Kevent64::default();
        assert_eq!(poll(queue.0, &mut event), 0);
        let invalid = Kevent64 {
            flags: EV_ENABLE | EV_RECEIPT,
            fflags: 0,
            udata: 18,
            ..note
        };
        assert_eq!(
            unsafe {
                kevent64(
                    queue.0,
                    &invalid,
                    1,
                    &mut event,
                    1,
                    KEVENT_FLAG_IMMEDIATE,
                    std::ptr::null(),
                )
            },
            1
        );
        assert_eq!(
            (event.flags, event.data),
            (EV_ENABLE | EV_RECEIPT | EV_ERROR, i64::from(libc::EINVAL))
        );
        assert_eq!(poll(queue.0, &mut event), 0);
        let ext = [654, 128];
        change_notes(
            queue.0,
            &[Kevent64 {
                flags: EV_ENABLE,
                udata: 19,
                ext,
                ..note
            }],
        );
        assert_eq!(poll(queue.0, &mut event), 1);
        assert_eq!(
            (event.flags, event.data, event.udata, event.ext),
            (EV_ADD | EV_DISABLE | EV_EOF | EV_ONESHOT, 0, 19, ext)
        );
        assert_eq!(poll(queue.0, &mut event), 0);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
#[test]
fn poll_can_touch_a_mach_note_with_clear_without_adding_an_edge_watch() {
    use std::os::fd::FromRawFd;

    let (backend, fd) = PollBackend::new().expect("portable backend");
    // SAFETY: PollBackend returns ownership of this queue descriptor.
    let _fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    let mut state = Queue::new(backend);
    let port = receive_port();
    let add = Kevent {
        ident: port as usize,
        filter: EVFILT_MACHPORT,
        flags: EV_ADD,
        ..Kevent::default()
    };
    let touch = Kevent {
        flags: EV_ADD | EV_CLEAR,
        udata: 18,
        ..add
    };
    assert_eq!(
        apply(&mut state, &touch, None),
        Err(crate::errno::from_host(libc::EINVAL))
    );
    assert_eq!(apply(&mut state, &add, None), Ok(()));
    assert_eq!(apply(&mut state, &touch, None), Ok(()));
    let kept = state
        .registrations
        .get(&change_key(&add))
        .expect("the original note");
    assert_eq!((kept.flags, kept.udata), (EV_ADD, 18));
    assert!(state.port_watch.is_empty());
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, port),
        KERN_SUCCESS
    );
}

#[test]
fn a_classic_mach_add_touches_udata_without_replacing_flags() {
    let queue = QueueFd::new();
    let port = receive_port();
    let mut note = Kevent {
        ident: port as usize,
        filter: EVFILT_MACHPORT,
        flags: EV_ADD,
        udata: 17,
        ..Kevent::default()
    };
    let mut event = Kevent::default();
    let timeout = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the queue and event records are owned by this test.
    unsafe {
        assert_eq!(
            kevent(queue.0, &note, 1, std::ptr::null_mut(), 0, &timeout),
            0
        );
        note.flags |= EV_ONESHOT | EV_CLEAR;
        note.udata = 18;
        assert_eq!(
            kevent(queue.0, &note, 1, std::ptr::null_mut(), 0, &timeout),
            0
        );
        send(port, 37, &[]);
        assert_eq!(
            kevent(queue.0, std::ptr::null(), 0, &mut event, 1, &timeout),
            1
        );
        assert_eq!((event.flags, event.udata), (EV_ADD, 18));
    }
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, port),
        KERN_SUCCESS
    );
}
