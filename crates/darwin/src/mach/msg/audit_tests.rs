use super::*;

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

/// A genuine kernel no-senders notification gets the canonical local audit
/// trailer, including after the initial LARGE receive has retained it.
#[test]
fn local_no_senders_notification_has_canonical_kernel_audit() {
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
    let receiver = space::receiver(notify).unwrap();
    assert!(receiver.ready());
    assert!(receiver.ready());
    drop(receiver);
    let moved = space::insert_receive(space::move_receive(notify).unwrap());
    let mut output = [0xa5u8; 128];
    assert_eq!(receive(moved, 3, &mut output, false), KERN_SUCCESS);
    assert_eq!(word(&output, 20), space::NOTIFY_NO_SENDERS as u32);
    let at = HEADER + 12;
    assert_eq!(word(&output, at + 4), 52);
    assert_eq!([word(&output, at + 12), word(&output, at + 16)], [0, 1]);
    assert_eq!(
        std::array::from_fn::<_, 8, _>(|i| word(&output, at + 20 + 4 * i)),
        [0; 8]
    );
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
