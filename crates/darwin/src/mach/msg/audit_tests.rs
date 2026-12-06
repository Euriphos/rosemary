use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MoveCheckpoint {
    Detached,
    Enqueued,
    EnqueueFailed,
}

type CheckpointHook = (MoveCheckpoint, Box<dyn FnOnce()>);

thread_local! {
    static MOVE_CHECKPOINT: std::cell::RefCell<Option<CheckpointHook>> = const {
        std::cell::RefCell::new(None)
    };
}

pub(super) fn reach_move_checkpoint(stage: MoveCheckpoint) {
    MOVE_CHECKPOINT.with(|slot| {
        let callback = {
            let mut hook = slot.borrow_mut();
            if hook
                .as_ref()
                .is_some_and(|(checkpoint, _)| *checkpoint == stage)
            {
                hook.take().map(|(_, callback)| callback)
            } else {
                None
            }
        };
        if let Some(callback) = callback {
            callback();
        }
    });
}

fn port() -> Name {
    let mut name = 0;
    unsafe {
        assert_eq!(
            space::mach_port_allocate(space::TASK_SELF, space::RIGHT_RECEIVE, &mut name),
            0
        )
    };
    assert_eq!(
        space::mach_port_insert_right(space::TASK_SELF, name, name, MAKE_SEND),
        0
    );
    name
}

fn post(port: Name, id: i32) {
    let mut header = [COPY_SEND, HEADER as u32, port, 0, 0, id as u32];
    unsafe {
        assert_eq!(
            mach_msg(
                header.as_mut_ptr().cast(),
                SEND_MSG,
                HEADER as u32,
                0,
                0,
                0,
                0
            ),
            0
        )
    };
}

fn receive(port: Name, selector: u32, buffer: &mut [u8], large: bool) -> i32 {
    unsafe {
        mach_msg(
            buffer.as_mut_ptr().cast(),
            RCV_MSG | RCV_TIMEOUT | ((selector << 24) as i32) | if large { RCV_LARGE } else { 0 },
            0,
            buffer.len() as u32,
            port,
            0,
            0,
        )
    }
}

#[test]
fn selected_trailers_have_native_packed_layout_sender_identity_sequence_and_context() {
    let port = port();
    assert_eq!(
        space::mach_port_set_context(space::TASK_SELF, port, 0x1234_5678_9abc_def0),
        0
    );
    let token = crate::audit::current_token().unwrap();
    for (sequence, (selector, length)) in [
        (0, 8),
        (1, 12),
        (2, 20),
        (3, 52),
        (4, 60),
        (7, 68),
        (15, 68),
    ]
    .into_iter()
    .enumerate()
    {
        post(port, 17);
        let mut buffer = [0xa5u8; 160];
        assert_eq!(receive(port, selector, &mut buffer, false), 0);
        assert_eq!(
            (word(&buffer, HEADER), word(&buffer, HEADER + 4)),
            (0, length)
        );
        if length >= 12 {
            assert_eq!(word(&buffer, HEADER + 8), sequence as u32);
        }
        if length >= 20 {
            assert_eq!(
                [word(&buffer, HEADER + 12), word(&buffer, HEADER + 16)],
                [token.values[1], token.values[2]]
            );
        }
        if length >= 52 {
            assert_eq!(
                std::array::from_fn::<_, 8, _>(|i| word(&buffer, HEADER + 20 + 4 * i)),
                token.values
            );
        }
        if length >= 60 {
            assert_eq!(
                u64::from_le_bytes(buffer[HEADER + 52..HEADER + 60].try_into().unwrap()),
                0x1234_5678_9abc_def0
            );
        }
        assert!(
            buffer[HEADER + length as usize..]
                .iter()
                .all(|byte| *byte == 0xa5)
        );
    }
    assert_eq!(space::mach_port_destroy(space::TASK_SELF, port), 0);
}

#[test]
fn a_large_peek_keeps_sequence_and_moving_the_receiver_resets_context_and_sequence() {
    let port = port();
    assert_eq!(
        space::mach_port_set_context(space::TASK_SELF, port, 0x3141_5926_5358_9793),
        0
    );
    let mut output = [0u8; 128];
    post(port, 0);
    assert_eq!(receive(port, 3, &mut output, false), 0);
    assert_eq!(word(&output, HEADER + 8), 0);
    post(port, 1);
    let mut small = [0xa5u8; 32];
    assert_eq!(receive(port, 3, &mut small, true), MACH_RCV_TOO_LARGE);
    assert_eq!(word(&small, 4), HEADER as u32);
    assert!(small[HEADER..].iter().all(|byte| *byte == 0xa5));
    let moved = space::move_receive(port).unwrap();
    let moved = space::insert_receive(moved);
    assert_eq!(receive(moved, 4, &mut output, false), 0);
    assert_eq!((word(&output, 20), word(&output, HEADER + 8)), (1, 0));
    assert_eq!(
        u64::from_le_bytes(output[HEADER + 52..HEADER + 60].try_into().unwrap()),
        0
    );
    post(port, 2);
    assert_eq!(receive(moved, 3, &mut output, false), 0);
    assert_eq!((word(&output, 20), word(&output, HEADER + 8)), (2, 1));
    assert_eq!(space::mach_port_deallocate(space::TASK_SELF, port), 0);
    assert_eq!(space::mach_port_destroy(space::TASK_SELF, moved), 0);
}

#[test]
fn a_strict_guard_hides_the_query_but_keeps_context_in_the_receive_trailer() {
    #[repr(C)]
    struct Options {
        flags: u32,
        qlimit: u32,
        reserved: [u64; 2],
    }
    let options = Options {
        flags: 0x31, // context as guard, insert send right, strict guard
        qlimit: 0,
        reserved: [0; 2],
    };
    let guard = 0x0fed_cba9_8765_4321;
    let mut name = MACH_PORT_NULL;
    assert_eq!(
        unsafe {
            space::mach_port_construct(
                space::TASK_SELF,
                (&raw const options).cast(),
                guard,
                &raw mut name,
            )
        },
        KERN_SUCCESS
    );
    let mut context = u64::MAX;
    assert_eq!(
        unsafe { space::mach_port_get_context(space::TASK_SELF, name, &raw mut context) },
        KERN_SUCCESS
    );
    assert_eq!(context, 0);
    post(name, 12);
    let mut output = [0u8; 128];
    assert_eq!(receive(name, 4, &mut output, false), MACH_MSG_SUCCESS);
    assert_eq!(
        u64::from_le_bytes(output[HEADER + 52..HEADER + 60].try_into().unwrap()),
        guard
    );
    assert_eq!(
        unsafe { space::mach_port_destruct(space::TASK_SELF, name, -1, guard) },
        KERN_SUCCESS
    );
}

#[test]
fn audit_identity_is_snapshotted_before_later_task_credential_changes() {
    const ISOLATED: &str = "ROSEMARY_TEST_AUDIT_CREDENTIAL_CHANGE";
    if std::env::var_os(ISOLATED).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mach::msg::audit_tests::audit_identity_is_snapshotted_before_later_task_credential_changes"])
            .env(ISOLATED, "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        // This fixture changes process-wide credentials. The other audit
        // fixtures can continue running concurrently in the parent.
        return;
    }
    struct Restore(server::credentials::Credentials);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::credentials::start(Some(self.0.clone()), server::credentials::SetId::default());
        }
    }
    let restore = Restore(crate::credentials::current());
    let port = port();
    let token = crate::audit::current_token().unwrap();
    post(port, 3);
    let mut changed = restore.0.clone();
    changed.euid = changed.euid.wrapping_add(1);
    crate::credentials::start(Some(changed), server::credentials::SetId::default());
    let mut output = [0u8; 128];
    assert_eq!(receive(port, 3, &mut output, false), 0);
    assert_eq!(
        std::array::from_fn::<_, 8, _>(|i| word(&output, HEADER + 20 + 4 * i)),
        token.values
    );
    assert_eq!(space::mach_port_destroy(space::TASK_SELF, port), 0);
    drop(restore);
}

#[test]
#[cfg(target_os = "linux")]
fn a_snapshot_cannot_claim_a_different_kernel_sender_pid() {
    let port = port();
    let address = space::address_of(port).unwrap();
    let mut packet = encode(COPY_SEND, 4, &Reference::NONE, &[], &[], &[]);
    trailer::Snapshot::sender().unwrap().append(&mut packet);
    let pid_offset = envelope::FIXED + 24 + 5 * 4;
    packet[pid_offset..pid_offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    wire::send(address, &packet, &[]).unwrap();
    let mut output = [0xa5u8; 128];
    assert_eq!(receive(port, 3, &mut output, false), MACH_RCV_BODY_ERROR);
    assert!(output.iter().all(|byte| *byte == 0xa5));
    let packet = encode(COPY_SEND, 5, &Reference::NONE, &[], &[], &[]);
    wire::send(address, &packet, &[]).unwrap();
    assert_eq!(
        receive(port, 3, &mut output, false),
        MACH_RCV_INVALID_TRAILER
    );
    assert_eq!(space::mach_port_destroy(space::TASK_SELF, port), 0);
}

fn local_no_senders_ports() -> (Name, Name) {
    let monitored = port();
    let notify = port();
    assert_eq!(
        unsafe {
            space::mach_port_request_notification(
                space::TASK_SELF,
                monitored,
                space::NOTIFY_NO_SENDERS,
                0,
                notify,
                MAKE_SEND_ONCE,
                core::ptr::null_mut(),
            )
        },
        KERN_SUCCESS,
    );
    (monitored, notify)
}

fn queued_local_no_senders() -> (Name, Name) {
    let (monitored, notify) = local_no_senders_ports();
    assert_eq!(
        space::mach_port_deallocate(space::TASK_SELF, monitored),
        KERN_SUCCESS
    );
    let mut small = [0xa5u8; 32];
    let status = unsafe {
        mach_msg(
            small.as_mut_ptr().cast(),
            RCV_MSG | RCV_TIMEOUT | RCV_LARGE | (3 << 24),
            0,
            small.len() as u32,
            notify,
            2000,
            MACH_PORT_NULL,
        )
    };
    assert_eq!(status, MACH_RCV_TOO_LARGE);
    assert_eq!(word(&small, 4), (HEADER + 12) as u32);
    (monitored, notify)
}

fn assert_local_kernel_notification(port: Name) {
    // Inspect the real production trailer twice before consuming it.
    for _ in 0..2 {
        let mut sequence = 0;
        let mut size = 0;
        let mut id = 0;
        let mut trailer = [0xa5; 52];
        let mut count = trailer.len() as u32;
        assert_eq!(
            unsafe {
                mach_port_peek(
                    space::TASK_SELF,
                    port,
                    3 << 24,
                    &mut sequence,
                    &mut size,
                    &mut id,
                    trailer.as_mut_ptr(),
                    &mut count,
                )
            },
            KERN_SUCCESS
        );
        assert_eq!(id, space::NOTIFY_NO_SENDERS);
        assert_eq!(size, (HEADER + 12) as u32);
        assert_eq!(count, 52);
        assert_eq!([word(&trailer, 12), word(&trailer, 16)], [0, 1]);
        assert_eq!(
            std::array::from_fn::<_, 8, _>(|i| word(&trailer, 20 + 4 * i)),
            [0; 8]
        );
    }
    let mut output = [0xa5u8; 128];
    assert_eq!(receive(port, 3, &mut output, false), KERN_SUCCESS);
    assert_eq!(word(&output, 20), space::NOTIFY_NO_SENDERS as u32);
    let at = HEADER + 12;
    assert_eq!(word(&output, at + 4), 52);
    assert_eq!([word(&output, at + 12), word(&output, at + 16)], [0, 1]);
    assert_eq!(
        std::array::from_fn::<_, 8, _>(|i| word(&output, at + 20 + 4 * i)),
        [0; 8]
    );
}

fn move_message(destination: Name, names: &[Name], timeout: bool) -> i32 {
    let size = HEADER + BODY + names.len() * DESCRIPTOR;
    let mut bytes = [BITS_COMPLEX | COPY_SEND, size as u32, destination, 0, 0, 41]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<u8>>();
    bytes.extend_from_slice(&(names.len() as u32).to_le_bytes());
    for name in names {
        bytes.extend_from_slice(&name.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, MOVE_RECEIVE as u8, DESCRIPTOR_PORT]);
    }
    unsafe {
        mach_msg(
            bytes.as_mut_ptr().cast(),
            SEND_MSG | if timeout { SEND_TIMEOUT } else { 0 },
            size as u32,
            0,
            MACH_PORT_NULL,
            0,
            MACH_PORT_NULL,
        )
    }
}

fn take_moved_receive(destination: Name) -> Name {
    let mut output = [0xa5u8; 128];
    let status = unsafe {
        mach_msg(
            output.as_mut_ptr().cast(),
            RCV_MSG | RCV_TIMEOUT,
            0,
            output.len() as u32,
            destination,
            2000,
            MACH_PORT_NULL,
        )
    };
    assert_eq!(status, KERN_SUCCESS);
    assert_eq!(word(&output, HEADER), 1);
    word(&output, HEADER + BODY)
}

/// A genuine kernel notification survives retained LARGE, readiness peeks,
/// direct local move and production Mach port peeks.
#[test]
fn local_no_senders_notification_has_canonical_kernel_audit() {
    let (monitored, notify) = queued_local_no_senders();
    let receiver = space::receiver(notify).unwrap();
    assert!(receiver.ready());
    assert!(receiver.ready());
    drop(receiver);
    let moved = space::insert_receive(space::move_receive(notify).unwrap());
    assert_local_kernel_notification(moved);
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, monitored),
        KERN_SUCCESS
    );
    assert_eq!(
        space::mach_port_deallocate(space::TASK_SELF, notify),
        KERN_SUCCESS
    );
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, moved),
        KERN_SUCCESS
    );
}

/// A valid first MOVE_RECEIVE is restored when a subsequent duplicate move
/// fails ordinary Mach descriptor validation, on all supported hosts.
#[test]
fn local_no_senders_notification_survives_failed_mach_message_move() {
    let (monitored, notify) = queued_local_no_senders();
    let destination = port();
    let address = space::address_of(notify).unwrap();
    assert_eq!(
        move_message(destination, &[notify, notify], false),
        MACH_SEND_INVALID_RIGHT
    );
    assert!(wire::in_transit_provenance(address).is_none());
    assert_local_kernel_notification(notify);
    for name in [monitored, notify, destination] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

/// Linux's bounded queue can reject an otherwise valid, fully prepared move.
/// The detached notification provenance must be restored on the send error.
#[test]
#[cfg(target_os = "linux")]
fn local_no_senders_notification_survives_mach_message_send_timeout() {
    let (monitored, notify) = queued_local_no_senders();
    let destination = port();
    let address = space::address_of(notify).unwrap();
    space::receiver(destination)
        .unwrap()
        .set_queue_limit(0)
        .unwrap();
    assert_eq!(
        move_message(destination, &[notify], true),
        MACH_SEND_TIMED_OUT
    );
    assert!(wire::in_transit_provenance(address).is_none());
    assert_local_kernel_notification(notify);
    for name in [monitored, notify, destination] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

/// A receive right carrying local provenance can itself be queued on a
/// locally moved receive right. Neither of the two transfers loses provenance.
#[test]
fn local_no_senders_notification_survives_mach_message_move() {
    let (monitored, notify) = queued_local_no_senders();
    let mailbox = port();
    let outer = port();
    assert_eq!(move_message(mailbox, &[notify], false), KERN_SUCCESS);
    assert_eq!(move_message(outer, &[mailbox], false), KERN_SUCCESS);
    let new_mailbox = take_moved_receive(outer);
    let new_notify = take_moved_receive(new_mailbox);
    assert_local_kernel_notification(new_notify);
    for name in [notify, mailbox] {
        assert_eq!(
            space::mach_port_deallocate(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
    for name in [monitored, outer, new_mailbox, new_notify] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

/// A queued receive right still has a destination in this process before it
/// has been adopted from the enclosing message.
#[test]
fn local_no_senders_notification_survives_move_to_mailbox_in_transit() {
    let (monitored, notify) = queued_local_no_senders();
    let mailbox = port();
    let outer = port();
    let mailbox_address = space::address_of(mailbox).unwrap();
    let notify_address = space::address_of(notify).unwrap();
    assert_eq!(move_message(outer, &[mailbox], false), KERN_SUCCESS);
    assert_eq!(move_message(mailbox, &[notify], false), KERN_SUCCESS);
    assert!(wire::in_transit_provenance(mailbox_address).is_some());
    assert!(wire::in_transit_provenance(notify_address).is_some());
    let new_mailbox = take_moved_receive(outer);
    assert!(wire::in_transit_provenance(mailbox_address).is_none());
    let new_notify = take_moved_receive(new_mailbox);
    assert!(wire::in_transit_provenance(notify_address).is_none());
    assert_local_kernel_notification(new_notify);
    for name in [notify, mailbox] {
        assert_eq!(
            space::mach_port_deallocate(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
    for name in [monitored, outer, new_mailbox, new_notify] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

fn notify_at_move_checkpoint(stage: MoveCheckpoint, monitored: Name, notify: Name) {
    let old = space::receiver(notify).unwrap();
    let address = old.address();
    MOVE_CHECKPOINT.with(|slot| {
        let previous = slot.replace(Some((
            stage,
            Box::new(move || {
                assert!(space::receiver(notify).is_none());
                assert!(wire::in_transit_provenance(address).is_none());
                assert_eq!(
                    space::mach_port_deallocate(space::TASK_SELF, monitored),
                    KERN_SUCCESS
                );
                assert_eq!(wire::poll_any(&[old.fd()], 2000), Some(0));
            }),
        )));
        assert!(previous.is_none());
    });
}

#[test]
fn no_senders_generated_before_outbound_registration_keeps_local_provenance() {
    let (monitored, notify) = local_no_senders_ports();
    let mailbox = port();
    notify_at_move_checkpoint(MoveCheckpoint::Detached, monitored, notify);
    assert_eq!(move_message(mailbox, &[notify], false), KERN_SUCCESS);
    let adopted = take_moved_receive(mailbox);
    assert_local_kernel_notification(adopted);
    assert_eq!(
        space::mach_port_deallocate(space::TASK_SELF, notify),
        KERN_SUCCESS
    );
    for name in [monitored, mailbox, adopted] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn no_senders_generated_after_cancel_and_before_rollback_keeps_local_provenance() {
    let (monitored, notify) = local_no_senders_ports();
    let mailbox = port();
    space::receiver(mailbox)
        .unwrap()
        .set_queue_limit(0)
        .unwrap();
    notify_at_move_checkpoint(MoveCheckpoint::EnqueueFailed, monitored, notify);
    assert_eq!(move_message(mailbox, &[notify], true), MACH_SEND_TIMED_OUT);
    assert_local_kernel_notification(notify);
    for name in [monitored, mailbox, notify] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

#[test]
fn an_adopted_name_can_move_again_before_the_first_send_commits() {
    let (monitored, notify) = queued_local_no_senders();
    let first_mailbox = port();
    let second_mailbox = port();
    let address = space::address_of(notify).unwrap();

    MOVE_CHECKPOINT.with(|slot| {
        let previous = slot.replace(Some((
            MoveCheckpoint::Enqueued,
            Box::new(move || {
                let adopted = take_moved_receive(first_mailbox);
                assert_eq!(adopted, notify);
                assert_eq!(
                    move_message(second_mailbox, &[adopted], false),
                    KERN_SUCCESS
                );
                assert!(wire::in_transit_provenance(address).is_some());
            }),
        )));
        assert!(previous.is_none());
    });

    assert_eq!(move_message(first_mailbox, &[notify], false), KERN_SUCCESS);
    assert!(wire::in_transit_provenance(address).is_some());
    let adopted = take_moved_receive(second_mailbox);
    assert_eq!(adopted, notify);
    assert_local_kernel_notification(adopted);
    for name in [monitored, first_mailbox, second_mailbox, adopted] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

#[test]
fn local_no_senders_notification_is_attested_when_generated_during_transit() {
    let (monitored, notify) = local_no_senders_ports();
    let mailbox = port();
    // The old handle cannot consume after the move, but its duplicate
    // transport fd lets us wait for delivery before adopting the right.
    let old_receiver = space::receiver(notify).unwrap();
    assert_eq!(move_message(mailbox, &[notify], false), KERN_SUCCESS);
    assert_eq!(wire::poll_any(&[old_receiver.fd()], 0), None);
    assert_eq!(
        space::mach_port_deallocate(space::TASK_SELF, monitored),
        KERN_SUCCESS
    );
    assert_eq!(wire::poll_any(&[old_receiver.fd()], 2000), Some(0));
    let adopted = take_moved_receive(mailbox);
    assert_local_kernel_notification(adopted);
    assert_eq!(
        space::mach_port_deallocate(space::TASK_SELF, notify),
        KERN_SUCCESS
    );
    for name in [monitored, mailbox, adopted] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_forked_child_cannot_look_up_its_parents_live_transit() {
    let notify = port();
    let mailbox = port();
    let address = space::address_of(notify).unwrap();
    assert_eq!(move_message(mailbox, &[notify], false), KERN_SUCCESS);
    assert!(wire::in_transit_provenance(address).is_some());
    // SAFETY: the PID mismatch takes the lock-free lookup path in the child.
    // The child exits without entering the test harness or touching the queue.
    let child = unsafe { libc::fork() };
    if child == 0 {
        let leaked = wire::in_transit_provenance(address).is_some();
        unsafe { libc::_exit(i32::from(leaked)) };
    }
    assert!(child > 0);
    let mut status = 0;
    assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
    assert_eq!(status, 0);
    assert!(wire::in_transit_provenance(address).is_some());
    let adopted = take_moved_receive(mailbox);
    assert!(wire::in_transit_provenance(address).is_none());
    for name in [mailbox, adopted] {
        assert_eq!(
            space::mach_port_destroy(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
}

#[test]
fn destroying_a_mailbox_discards_its_local_transit_index() {
    let (monitored, notify) = queued_local_no_senders();
    let mailbox = port();
    let address = space::address_of(notify).unwrap();
    assert_eq!(move_message(mailbox, &[notify], false), KERN_SUCCESS);
    assert!(wire::in_transit_provenance(address).is_some());
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, mailbox),
        KERN_SUCCESS
    );
    assert!(wire::in_transit_provenance(address).is_none());
    assert_eq!(
        space::mach_port_deallocate(space::TASK_SELF, notify),
        KERN_SUCCESS
    );
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, monitored),
        KERN_SUCCESS
    );
}

#[test]
#[cfg(target_os = "linux")]
fn circular_local_receive_moves_do_not_retain_a_provenance_cycle() {
    const ISOLATED: &str = "ROSEMARY_TEST_CIRCULAR_LOCAL_RECEIVE_MOVES";
    if std::env::var_os(ISOLATED).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mach::msg::audit_tests::circular_local_receive_moves_do_not_retain_a_provenance_cycle"])
            .env(ISOLATED, "1").output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }
    // The two actual queues may carry circular receive rights until this
    // isolated process exits, but the local receipt ownership must not.
    let first = port();
    let second = port();
    let first_address = space::address_of(first).unwrap();
    let second_address = space::address_of(second).unwrap();
    let old_receiver = space::receiver(second).unwrap();
    let stale = old_receiver.local_provenance().unwrap();
    assert_eq!(move_message(second, &[first], false), KERN_SUCCESS);
    assert!(wire::in_transit_provenance(first_address).is_some());
    assert_eq!(move_message(first, &[second], true), KERN_SUCCESS);
    assert!(wire::in_transit_provenance(first_address).is_none());
    assert!(wire::in_transit_provenance(second_address).is_none());
    assert!(!stale.is_local());
    assert!(wire::receive_owner_changed(
        &old_receiver.receive(0).err().unwrap()
    ));
}

#[test]
fn a_mailbox_moved_to_another_process_does_not_export_local_provenance() {
    use std::io::{BufRead, Write};
    const ISOLATED: &str = "ROSEMARY_TEST_REMOTE_TRANSIT_DESTINATION";
    const ADDRESS: &str = "local-transit-test-address:";
    if std::env::var_os(ISOLATED).is_some() {
        let inbox = port();
        println!("{ADDRESS}{}", space::address_of(inbox).unwrap());
        std::io::stdout().flush().unwrap();
        let mailbox = take_moved_receive(inbox);
        let notify = take_moved_receive(mailbox);
        let mut sequence = 0;
        let mut size = 0;
        let mut id = 0;
        let mut trailer = [0xa5; 52];
        let mut count = trailer.len() as u32;
        // The genuinely queued notification is present, but its old process
        // is the only one that could establish the origin.
        assert_eq!(
            unsafe {
                mach_port_peek(
                    space::TASK_SELF,
                    notify,
                    3 << 24,
                    &mut sequence,
                    &mut size,
                    &mut id,
                    trailer.as_mut_ptr(),
                    &mut count,
                )
            },
            KERN_FAILURE
        );
        let mut output = [0xa5u8; 128];
        assert_eq!(receive(notify, 0, &mut output, false), KERN_SUCCESS);
        assert_eq!(word(&output, 20), space::NOTIFY_NO_SENDERS as u32);
        for name in [inbox, mailbox, notify] {
            assert_eq!(
                space::mach_port_destroy(space::TASK_SELF, name),
                KERN_SUCCESS
            );
        }
        return;
    }

    let (monitored, notify) = queued_local_no_senders();
    let mailbox = port();
    let address = space::address_of(notify).unwrap();
    assert_eq!(move_message(mailbox, &[notify], false), KERN_SUCCESS);
    assert!(wire::in_transit_provenance(address).is_some());
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "mach::msg::audit_tests::a_mailbox_moved_to_another_process_does_not_export_local_provenance", "--nocapture"])
        .env(ISOLATED, "1").stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let destination: wire::Address = (&mut stdout)
        .lines()
        .map_while(Result::ok)
        .find_map(|line| {
            line.find(ADDRESS)
                .map(|at| line[at + ADDRESS.len()..].to_string())
        })
        .expect("child published a normal Mach mailbox")
        .parse()
        .unwrap();
    let remote = space::insert_send(destination);
    let old_receiver = space::receiver(mailbox).unwrap();
    let stale = old_receiver.local_provenance().unwrap();
    assert_eq!(move_message(remote, &[mailbox], false), KERN_SUCCESS);
    assert!(wire::in_transit_provenance(address).is_none());
    assert!(!stale.is_local());
    assert!(wire::receive_owner_changed(
        &old_receiver.receive(0).err().unwrap()
    ));
    assert!(child.wait().unwrap().success());
    for name in [remote, mailbox, notify] {
        assert_eq!(
            space::mach_port_deallocate(space::TASK_SELF, name),
            KERN_SUCCESS
        );
    }
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, monitored),
        KERN_SUCCESS
    );
}

/// A remote runtime still sends genuine notifications, but the receiver
/// cannot establish their kernel provenance across the portable wire boundary.
#[test]
fn remote_no_senders_notification_keeps_body_without_attested_kernel_identity() {
    const DESTINATION: &str = "ROSEMARY_TEST_REMOTE_KERNEL_NOTIFICATION";
    if let Ok(destination) = std::env::var(DESTINATION) {
        let destination: wire::Address = destination.parse().unwrap();
        let mut monitored = Vec::new();
        for _ in 0..2 {
            let name = port();
            let notify = space::insert_send_once(destination);
            assert_eq!(
                unsafe {
                    space::mach_port_request_notification(
                        space::TASK_SELF,
                        name,
                        space::NOTIFY_NO_SENDERS,
                        0,
                        notify,
                        MOVE_SEND_ONCE,
                        core::ptr::null_mut(),
                    )
                },
                KERN_SUCCESS
            );
            assert_eq!(
                space::mach_port_deallocate(space::TASK_SELF, name),
                KERN_SUCCESS
            );
            monitored.push(name);
        }
        // Keep the child alive until receiving is finished.
        assert_eq!(
            std::io::Read::read(&mut std::io::stdin(), &mut [0u8]).unwrap(),
            0
        );
        for name in monitored {
            assert_eq!(
                space::mach_port_destroy(space::TASK_SELF, name),
                KERN_SUCCESS
            );
        }
        return;
    }

    let notify = port();
    let address = space::address_of(notify).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "mach::msg::audit_tests::remote_no_senders_notification_keeps_body_without_attested_kernel_identity",
        ])
        .env(DESTINATION, address.to_string())
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = [0xa5u8; 128];
    let status = unsafe {
        mach_msg(
            output.as_mut_ptr().cast(),
            RCV_MSG | RCV_TIMEOUT | (3 << 24),
            0,
            output.len() as u32,
            notify,
            2000,
            MACH_PORT_NULL,
        )
    };
    assert_eq!(status, MACH_RCV_INVALID_TRAILER);
    assert!(output.iter().all(|byte| *byte == 0xa5));
    let status = unsafe {
        mach_msg(
            output.as_mut_ptr().cast(),
            RCV_MSG | RCV_TIMEOUT,
            0,
            output.len() as u32,
            notify,
            2000,
            MACH_PORT_NULL,
        )
    };
    assert_eq!(status, KERN_SUCCESS);
    assert_eq!(word(&output, 20), space::NOTIFY_NO_SENDERS as u32);
    assert_eq!(word(&output, 4), (HEADER + 12) as u32);
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert_eq!(
        space::mach_port_destroy(space::TASK_SELF, notify),
        KERN_SUCCESS
    );
}
