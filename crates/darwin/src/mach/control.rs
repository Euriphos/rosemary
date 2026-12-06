//! A task's control port: how one task works on another's port space.
//!
//! On Darwin a task right is a port the kernel answers, and the port calls
//! that take a task are messages to it. Here each process answers its own, on
//! a thread of its own, at an address that any holder of a right to the task
//! works out from its pid and image. That is as open as `task_for_pid` here,
//! which hands any guest a right to any other.
//!
//! A right an operation hands back travels in the reply as a port descriptor,
//! so it crosses as every other right does.

use std::sync::Mutex;

use super::kern::*;
use super::msg::{self, BITS_COMPLEX, BODY, HEADER, descriptor};
use super::space::{self, MACH_PORT_NULL, Name, PortOptions};
use super::wire::{Address, Receiver};

/// `mach_msg` ids of a request and its reply; Darwin's MIG uses other ranges.
const REQUEST_ID: i32 = 0x5243_5400;
const REPLY_ID: i32 = REQUEST_ID + 100;

/// How long a caller waits for the task to answer.
///
/// FIXME (ACCURACY): Darwin's kernel answers for a task whatever its threads
/// are doing; here a task whose threads are all suspended, the control
/// thread's included, answers nothing and the call fails with `KERN_FAILURE`.
const TIMEOUT_MS: u32 = 10_000;

/// The `mach_port_info_t` words a `mach_port_set_attributes` request carries
/// at most; `mach_port_limits` and its kin are one or two.
pub const MAX_INFO: usize = 16;

/// What a request asks of the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Allocate {
        right: u32,
    },
    Deallocate {
        name: Name,
    },
    Extract {
        name: Name,
        disposition: u32,
    },
    SetAttributes {
        name: Name,
        flavor: i32,
        info: [u32; MAX_INFO],
        count: u32,
    },
    Construct {
        options: PortOptions,
        context: u64,
    },
    Destruct {
        name: Name,
        send_delta: i32,
        guard: u64,
    },
    GetContext {
        name: Name,
    },
    SetContext {
        name: Name,
        context: u64,
    },
    GetAttributes {
        name: Name,
        flavor: i32,
        count: u32,
    },
}

const ALLOCATE: u32 = 1;
const DEALLOCATE: u32 = 2;
const EXTRACT: u32 = 3;
const SET_ATTRIBUTES: u32 = 4;
const CONSTRUCT: u32 = 5;
const DESTRUCT: u32 = 6;
const GET_CONTEXT: u32 = 7;
const SET_CONTEXT: u32 = 8;
const GET_ATTRIBUTES: u32 = 9;

/// The request after the header: op, image, name, argument, flavor, count,
/// and the attribute words.
const REQUEST_LEN: usize = HEADER + 4 + 8 + 4 + 4 + 4 + 4 + MAX_INFO * 4;

/// The reply after the header: one port descriptor, the result, and a name.
const REPLY_LEN: usize = HEADER + BODY + descriptor::PORT_LEN + 4 + 4;
const REPLY_RESULT_AT: usize = HEADER + BODY + descriptor::PORT_LEN;
const VALUE_REPLY_LEN: usize = REPLY_LEN + size_of::<u64>();

/// What a request answered: the result, a name in the task's space for
/// `Allocate`, and a right in the caller's space with the type it arrived as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Answer {
    pub result: i32,
    pub name: Name,
    pub right: Option<(Name, u32)>,
    pub value: Option<u64>,
}

/// The control port's address for the task `pid` at `image`.
pub fn address(pid: i32, image: u64) -> Address {
    // splitmix64, so neighbouring pids are far apart and nothing lands on the
    // small addresses; never zero, which is `MACH_PORT_NULL`'s.
    let mut z = (u64::from(pid as u32) << 32 ^ image).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)).max(1)
}

/// The host pid this process's control port was started for.
static STARTED: Mutex<Option<i32>> = Mutex::new(None);

/// Start answering for this task, once per process: at check-in, and again
/// in a `fork` child, which is a task of its own.
pub fn start() {
    let host = crate::process::host_self();
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    if *started == Some(host) {
        return;
    }
    let Some((pid, image)) = space::task_of(space::TASK_SELF) else {
        return;
    };
    let port = match Receiver::bind_at(address(pid, image)) {
        Ok(port) => port,
        Err(error) => {
            eprintln!(
                "rosemary: no control port for this task ({error}); other tasks cannot work \
                 on its ports"
            );
            return;
        }
    };
    let name = space::insert_receive(port);
    let spawned = std::thread::Builder::new()
        .name("mach control".into())
        .spawn(move || serve(name, image));
    if spawned.is_ok() {
        *started = Some(host);
    }
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn pair(words: &[u32], at: usize) -> u64 {
    u64::from(words[at]) | (u64::from(words[at + 1]) << 32)
}

fn put_pair(words: &mut [u32], at: usize, value: u64) {
    words[at] = value as u32;
    words[at + 1] = (value >> 32) as u32;
}

/// Answer requests on `port` for as long as the process lives.
fn serve(port: Name, image: u64) {
    let mut buffer = vec![0u8; REQUEST_LEN + 256];
    loop {
        // SAFETY: a buffer of the length given.
        let rc = unsafe {
            msg::mach_msg(
                buffer.as_mut_ptr().cast(),
                msg::RCV_MSG,
                0,
                buffer.len() as u32,
                port,
                0,
                MACH_PORT_NULL,
            )
        };
        if rc != MACH_MSG_SUCCESS {
            continue;
        }
        let reply = word(&buffer, 8);
        let size = word(&buffer, 4) as usize;
        let request = (word(&buffer, 20) as i32 == REQUEST_ID && size >= REQUEST_LEN)
            .then(|| decode(&buffer))
            .flatten();
        match request {
            Some((asked_image, op)) if reply != MACH_PORT_NULL => {
                let answer = match asked_image == image {
                    true => perform(op),
                    // A right to an image `exec` replaced is a dead name.
                    false => Done::Failed(MACH_SEND_INVALID_DEST),
                };
                answer.send(reply);
            }
            _ if reply != MACH_PORT_NULL => {
                space::mach_port_deallocate(space::TASK_SELF, reply);
            }
            _ => {}
        }
    }
}

fn decode(bytes: &[u8]) -> Option<(u64, Op)> {
    let at = HEADER;
    let image = u64::from_le_bytes(bytes[at + 4..at + 12].try_into().ok()?);
    let name = word(bytes, at + 12);
    let argument = word(bytes, at + 16);
    let flavor = word(bytes, at + 20) as i32;
    let count = word(bytes, at + 24);
    let mut info = [0u32; MAX_INFO];
    for (i, slot) in info.iter_mut().enumerate() {
        *slot = word(bytes, at + 28 + i * 4);
    }
    let op = match word(bytes, at) {
        ALLOCATE => Op::Allocate { right: argument },
        DEALLOCATE => Op::Deallocate { name },
        EXTRACT => Op::Extract {
            name,
            disposition: argument,
        },
        SET_ATTRIBUTES => Op::SetAttributes {
            name,
            flavor,
            info,
            count: count.min(MAX_INFO as u32),
        },
        CONSTRUCT => Op::Construct {
            options: PortOptions {
                flags: argument,
                qlimit: flavor as u32,
                reserved: [pair(&info, 0), pair(&info, 2)],
            },
            context: pair(&info, 4),
        },
        DESTRUCT => Op::Destruct {
            name,
            send_delta: argument as i32,
            guard: pair(&info, 0),
        },
        GET_CONTEXT => Op::GetContext { name },
        SET_CONTEXT => Op::SetContext {
            name,
            context: pair(&info, 0),
        },
        GET_ATTRIBUTES => Op::GetAttributes {
            name,
            flavor,
            count,
        },
        _ => return None,
    };
    Some((image, op))
}

fn encode(image: u64, op: Op) -> Vec<u8> {
    let mut words = [0; MAX_INFO];
    let (kind, name, argument, flavor, info, count) = match op {
        Op::Allocate { right } => (ALLOCATE, MACH_PORT_NULL, right, 0, [0; MAX_INFO], 0),
        Op::Deallocate { name } => (DEALLOCATE, name, 0, 0, [0; MAX_INFO], 0),
        Op::Extract { name, disposition } => (EXTRACT, name, disposition, 0, [0; MAX_INFO], 0),
        Op::SetAttributes {
            name,
            flavor,
            info,
            count,
        } => (SET_ATTRIBUTES, name, 0, flavor, info, count),
        Op::Construct { options, context } => {
            put_pair(&mut words, 0, options.reserved[0]);
            put_pair(&mut words, 2, options.reserved[1]);
            put_pair(&mut words, 4, context);
            (
                CONSTRUCT,
                MACH_PORT_NULL,
                options.flags,
                options.qlimit as i32,
                words,
                0,
            )
        }
        Op::Destruct {
            name,
            send_delta,
            guard,
        } => {
            put_pair(&mut words, 0, guard);
            (DESTRUCT, name, send_delta as u32, 0, words, 0)
        }
        Op::GetContext { name } => (GET_CONTEXT, name, 0, 0, words, 0),
        Op::SetContext { name, context } => {
            put_pair(&mut words, 0, context);
            (SET_CONTEXT, name, 0, 0, words, 0)
        }
        Op::GetAttributes {
            name,
            flavor,
            count,
        } => (GET_ATTRIBUTES, name, 0, flavor, words, count),
    };
    let mut out = Vec::with_capacity(REQUEST_LEN - HEADER);
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&image.to_le_bytes());
    out.extend_from_slice(&name.to_le_bytes());
    out.extend_from_slice(&argument.to_le_bytes());
    out.extend_from_slice(&flavor.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    for word in info {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out
}

/// What the task did, before it is sent back.
enum Done {
    Failed(i32),
    Allocated(Name),
    Value(u64),
    Succeeded,
    /// A right of this task's to send back with `disposition`.
    Right {
        name: Name,
        disposition: u32,
    },
}

fn perform(op: Op) -> Done {
    let finish = |rc: i32, value: Done| {
        if rc == KERN_SUCCESS {
            value
        } else {
            Done::Failed(rc)
        }
    };
    let result = |rc: i32| finish(rc, Done::Succeeded);
    match op {
        Op::Allocate { right } => {
            let mut name = MACH_PORT_NULL;
            // SAFETY: a local for the out-parameter.
            match unsafe { space::mach_port_allocate(space::TASK_SELF, right, &mut name) } {
                KERN_SUCCESS => Done::Allocated(name),
                error => Done::Failed(error),
            }
        }
        Op::Deallocate { name } => result(space::mach_port_deallocate(space::TASK_SELF, name)),
        Op::Construct { options, context } => {
            let mut name = MACH_PORT_NULL;
            // SAFETY: local options and a writable port name.
            let rc = unsafe {
                space::mach_port_construct(space::TASK_SELF, &options, context, &mut name)
            };
            finish(rc, Done::Allocated(name))
        }
        Op::Destruct {
            name,
            send_delta,
            guard,
        } => {
            // SAFETY: this operation takes only scalar arguments.
            result(unsafe { space::mach_port_destruct(space::TASK_SELF, name, send_delta, guard) })
        }
        Op::GetContext { name } => {
            let mut context = 0;
            // SAFETY: a writable local for the context.
            let rc = unsafe { space::mach_port_get_context(space::TASK_SELF, name, &mut context) };
            finish(rc, Done::Value(context))
        }
        Op::SetContext { name, context } => result(space::mach_port_set_context(
            space::TASK_SELF,
            name,
            context,
        )),
        Op::GetAttributes {
            name,
            flavor,
            count,
        } => {
            let mut info = [0u32; MAX_INFO];
            let mut count = count.min(MAX_INFO as u32);
            // SAFETY: count never exceeds the output array's capacity.
            let rc = unsafe {
                space::mach_port_get_attributes(
                    space::TASK_SELF,
                    name,
                    flavor,
                    info.as_mut_ptr().cast(),
                    &mut count,
                )
            };
            finish(rc, Done::Value(pair(&[info[0], count], 0)))
        }
        Op::SetAttributes {
            name,
            flavor,
            mut info,
            count,
        } => {
            // SAFETY: the control request keeps its attribute words in this array.
            result(unsafe {
                space::mach_port_set_attributes(
                    space::TASK_SELF,
                    name,
                    flavor,
                    info.as_mut_ptr().cast(),
                    count.min(MAX_INFO as u32),
                )
            })
        }
        Op::Extract { name, disposition } => {
            let known = matches!(
                disposition,
                msg::MOVE_RECEIVE
                    | msg::MOVE_SEND
                    | msg::MOVE_SEND_ONCE
                    | msg::COPY_SEND
                    | msg::MAKE_SEND
                    | msg::MAKE_SEND_ONCE
            );
            let mut kind = 0;
            // SAFETY: a local for the out-parameter.
            let held = unsafe { space::mach_port_type(space::TASK_SELF, name, &mut kind) };
            match (known, held) {
                (false, _) => Done::Failed(KERN_INVALID_VALUE),
                (true, KERN_SUCCESS) => Done::Right { name, disposition },
                (true, _) => Done::Failed(KERN_INVALID_NAME),
            }
        }
    }
}

impl Done {
    /// Answer on the send-once right `reply`.
    fn send(self, reply: Name) {
        let (result, name, right, value) = match self {
            Done::Failed(error) => (error, MACH_PORT_NULL, None, None),
            Done::Allocated(name) => (KERN_SUCCESS, name, None, None),
            Done::Value(value) => (KERN_SUCCESS, MACH_PORT_NULL, None, Some(value)),
            Done::Succeeded => (KERN_SUCCESS, MACH_PORT_NULL, None, None),
            Done::Right { name, disposition } => (
                KERN_SUCCESS,
                MACH_PORT_NULL,
                Some((name, disposition)),
                None,
            ),
        };
        if send_reply(reply, result, name, right, value) == MACH_MSG_SUCCESS {
            return;
        }
        // The right could not go: a disposition the name does not hold.
        if right.is_some()
            && send_reply(reply, KERN_INVALID_RIGHT, MACH_PORT_NULL, None, None) == MACH_MSG_SUCCESS
        {
            return;
        }
        // The requester may have timed out and destroyed its receive right.
        space::mach_port_deallocate(space::TASK_SELF, reply);
    }
}

fn send_reply(
    reply: Name,
    result: i32,
    name: Name,
    right: Option<(Name, u32)>,
    value: Option<u64>,
) -> i32 {
    let (port, disposition) = right.unwrap_or((MACH_PORT_NULL, msg::COPY_SEND));
    let size = if value.is_some() {
        VALUE_REPLY_LEN
    } else {
        REPLY_LEN
    };
    let mut bytes = Vec::with_capacity(size);
    bytes.extend_from_slice(&(BITS_COMPLEX | msg::MOVE_SEND_ONCE).to_le_bytes());
    bytes.extend_from_slice(&(size as u32).to_le_bytes());
    bytes.extend_from_slice(&reply.to_le_bytes());
    bytes.extend_from_slice(&MACH_PORT_NULL.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&REPLY_ID.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&port.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&[0, 0, disposition as u8, descriptor::PORT]);
    bytes.extend_from_slice(&result.to_le_bytes());
    bytes.extend_from_slice(&name.to_le_bytes());
    if let Some(value) = value {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    // SAFETY: a whole message of the size in its header.
    unsafe {
        msg::mach_msg(
            bytes.as_mut_ptr().cast(),
            msg::SEND_MSG,
            bytes.len() as u32,
            0,
            MACH_PORT_NULL,
            0,
            MACH_PORT_NULL,
        )
    }
}

/// Have the task `task` names - `pid` at `image` - do `op`.
///
/// A task that is gone turns `task` into a dead name, as the kernel does on
/// Darwin, and answers what sending to one answers.
pub(crate) fn request(task: Name, pid: i32, image: u64, op: Op) -> Result<Answer, i32> {
    match request_at(address(pid, image), image, op) {
        Err(MACH_SEND_INVALID_DEST) => {
            let alive = crate::process::describe(pid).is_some_and(|p| p.image == image);
            match alive {
                // Alive, and answering nothing at that address.
                true => Err(KERN_FAILURE),
                false => {
                    space::task_died(task);
                    Err(MACH_SEND_INVALID_DEST)
                }
            }
        }
        other => other,
    }
}

fn request_at(address: Address, image: u64, op: Op) -> Result<Answer, i32> {
    let destination = space::insert_send(address);
    let mut reply = MACH_PORT_NULL;
    // SAFETY: a local for the out-parameter.
    let rc =
        unsafe { space::mach_port_allocate(space::TASK_SELF, space::RIGHT_RECEIVE, &mut reply) };
    if rc != KERN_SUCCESS {
        space::mach_port_deallocate(space::TASK_SELF, destination);
        return Err(rc);
    }
    let body = encode(image, op);
    let mut buffer = vec![0u8; REPLY_LEN + 256];
    let bits = msg::COPY_SEND | msg::MAKE_SEND_ONCE << msg::BITS_LOCAL_SHIFT;
    let size = HEADER + body.len();
    buffer[..4].copy_from_slice(&bits.to_le_bytes());
    buffer[4..8].copy_from_slice(&(size as u32).to_le_bytes());
    buffer[8..12].copy_from_slice(&destination.to_le_bytes());
    buffer[12..16].copy_from_slice(&reply.to_le_bytes());
    buffer[16..20].copy_from_slice(&0u32.to_le_bytes());
    buffer[20..24].copy_from_slice(&REQUEST_ID.to_le_bytes());
    buffer[HEADER..size].copy_from_slice(&body);
    // SAFETY: a buffer holding the request and room for the reply.
    let rc = unsafe {
        msg::mach_msg(
            buffer.as_mut_ptr().cast(),
            msg::SEND_MSG | msg::RCV_MSG | msg::RCV_TIMEOUT,
            size as u32,
            buffer.len() as u32,
            reply,
            TIMEOUT_MS,
            MACH_PORT_NULL,
        )
    };
    space::mach_port_deallocate(space::TASK_SELF, destination);
    space::destroy(reply);
    match rc {
        MACH_MSG_SUCCESS => {}
        MACH_RCV_TIMED_OUT => return Err(KERN_FAILURE),
        error => return Err(error),
    }
    let size = word(&buffer, 4) as usize;
    if word(&buffer, 20) as i32 != REPLY_ID || size < REPLY_LEN {
        return Err(KERN_FAILURE);
    }
    let result = word(&buffer, REPLY_RESULT_AT) as i32;
    if result == MACH_SEND_INVALID_DEST {
        return Err(result);
    }
    let port = word(&buffer, HEADER + BODY);
    let arrived = u32::from(buffer[HEADER + BODY + descriptor::DISPOSITION_AT]);
    Ok(Answer {
        result,
        name: word(&buffer, REPLY_RESULT_AT + 4),
        right: (port != MACH_PORT_NULL).then_some((port, arrived)),
        value: (size >= VALUE_REPLY_LEN).then(|| {
            u64::from_le_bytes(
                buffer[REPLY_LEN..VALUE_REPLY_LEN]
                    .try_into()
                    .expect("eight bytes"),
            )
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A control port of this process's own at a fresh address, answering on
    /// its own thread, as another task's would.
    fn served(image: u64) -> Address {
        let address = super::super::wire::fresh_address();
        let name = space::insert_receive(Receiver::bind_at(address).unwrap());
        std::thread::spawn(move || serve(name, image));
        address
    }

    #[test]
    fn a_failed_control_reply_releases_its_send_once_right() {
        let reply = space::insert_send_once(super::super::wire::fresh_address());
        Done::Succeeded.send(reply);
        assert_eq!(space::destination(reply), Err(MACH_SEND_INVALID_DEST));
    }

    #[test]
    fn a_task_hands_back_a_send_right_from_its_space() {
        let image = 41;
        let address = served(image);
        let mut port = MACH_PORT_NULL;
        // SAFETY: a local for the out-parameter.
        unsafe { space::mach_port_allocate(space::TASK_SELF, space::RIGHT_RECEIVE, &mut port) };
        let receiver = space::address_of(port).unwrap();
        let theirs = space::insert_send(receiver);
        let answer = request_at(
            address,
            image,
            Op::Extract {
                name: theirs,
                disposition: msg::COPY_SEND,
            },
        )
        .unwrap();
        assert_eq!(answer.result, KERN_SUCCESS);
        let (name, arrived) = answer.right.expect("a right came back");
        assert_eq!(
            arrived,
            msg::MOVE_SEND,
            "it arrives as MACH_MSG_TYPE_PORT_SEND"
        );
        assert_eq!(space::address_of(name), Some(receiver));
        space::destroy(port);
    }

    #[test]
    fn a_task_allocates_a_receive_right_and_makes_a_send_once_right_to_it() {
        let image = 42;
        let address = served(image);
        let allocated = request_at(
            address,
            image,
            Op::Allocate {
                right: space::RIGHT_RECEIVE,
            },
        )
        .unwrap();
        assert_eq!(allocated.result, KERN_SUCCESS);
        assert!(space::receiver(allocated.name).is_some());

        let extracted = request_at(
            address,
            image,
            Op::Extract {
                name: allocated.name,
                disposition: msg::MAKE_SEND_ONCE,
            },
        )
        .unwrap();
        let (_, arrived) = extracted.right.expect("a right came back");
        assert_eq!(arrived, msg::MOVE_SEND_ONCE);
        space::destroy(allocated.name);
    }

    #[test]
    fn a_name_the_task_does_not_hold_is_refused() {
        let image = 43;
        let address = served(image);
        let answer = request_at(
            address,
            image,
            Op::Extract {
                name: 0x7fff_fff3,
                disposition: msg::MOVE_SEND,
            },
        )
        .unwrap();
        assert_eq!(answer.result, KERN_INVALID_NAME);
        assert_eq!(answer.right, None);
    }

    #[test]
    fn a_request_for_a_replaced_image_finds_a_dead_task() {
        let address = served(44);
        let answer = request_at(address, 45, Op::Deallocate { name: 1 });
        assert_eq!(answer, Err(MACH_SEND_INVALID_DEST));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_remote_task_constructs_inspects_and_destroys_its_port() {
        use std::io::{BufRead, Read, Write};
        use std::process::{Command, Stdio};

        const CHILD: &str = "ROSEMARY_TEST_MACH_CONTROL_CHILD";
        const READY: &str = "control-port-ready ";
        if std::env::var_os(CHILD).is_some() {
            start();
            let (pid, image) = space::task_of(space::TASK_SELF).unwrap();
            println!("{READY}{pid} {image}");
            std::io::stdout().flush().unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
            return;
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mach::control::tests::a_remote_task_constructs_inspects_and_destroys_its_port",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut child_output = std::io::BufReader::new(child.stdout.take().unwrap());
        let (pid, image) = child_output
            .by_ref()
            .lines()
            .map_while(Result::ok)
            .find_map(|line| {
                let (_, ids) = line.split_once(READY)?;
                let (pid, image) = ids.split_once(' ')?;
                Some((pid.parse().ok()?, image.parse().ok()?))
            })
            .expect("the child started a Mach control port");
        assert_eq!(pid as u32, child.id());
        let task = space::insert_task(pid, image);
        assert_ne!(task, space::TASK_SELF);

        const INITIAL_CONTEXT: u64 = 0xffee_aa00_1122_3344;
        const UPDATED_CONTEXT: u64 = 0x1234_5678_aabb_ccdd;
        const LIMITS_INFO: i32 = 1;
        let mut options = PortOptions {
            flags: 0x13,
            qlimit: 1025,
            ..PortOptions::default()
        };
        let mut name = 99;
        // SAFETY: these operations receive complete local structs and writable outputs.
        unsafe {
            assert_eq!(
                space::mach_port_construct(task, &options, INITIAL_CONTEXT, &mut name),
                KERN_INVALID_VALUE
            );
            assert_eq!(name, 99);
            options.qlimit = 1024;
            assert_eq!(
                space::mach_port_construct(task, &options, INITIAL_CONTEXT, &mut name),
                KERN_SUCCESS
            );
            let mut context = 0;
            assert_eq!(
                space::mach_port_get_context(task, name, &mut context),
                KERN_SUCCESS
            );
            assert_eq!(context, INITIAL_CONTEXT);
            assert_eq!(
                space::mach_port_set_context(task, name, UPDATED_CONTEXT),
                KERN_SUCCESS
            );
            assert_eq!(
                space::mach_port_get_context(task, name, &mut context),
                KERN_SUCCESS
            );
            assert_eq!(context, UPDATED_CONTEXT);

            let (mut limit, mut count) = (0u32, 1);
            assert_eq!(
                space::mach_port_get_attributes(
                    task,
                    name,
                    LIMITS_INFO,
                    (&raw mut limit).cast(),
                    &mut count
                ),
                KERN_SUCCESS
            );
            assert_eq!((limit, count), (1024, 1));
            let updated_limit = 16u32;
            assert_eq!(
                space::mach_port_set_attributes(
                    task,
                    name,
                    LIMITS_INFO,
                    (&raw const updated_limit).cast(),
                    count
                ),
                KERN_SUCCESS
            );
            assert_eq!(
                space::mach_port_get_attributes(
                    task,
                    name,
                    LIMITS_INFO,
                    (&raw mut limit).cast(),
                    &mut count
                ),
                KERN_SUCCESS
            );
            assert_eq!((limit, count), (16, 1));
            assert_eq!(
                space::mach_port_get_attributes(
                    task,
                    MACH_PORT_NULL,
                    LIMITS_INFO,
                    (&raw mut limit).cast(),
                    &mut count
                ),
                KERN_SUCCESS
            );
            assert_eq!((limit, count), (16, 0));

            assert_eq!(
                space::mach_port_destruct(task, name, -2, UPDATED_CONTEXT),
                KERN_INVALID_VALUE
            );
            assert_eq!(
                space::mach_port_destruct(task, name, -1, INITIAL_CONTEXT),
                KERN_INVALID_ARGUMENT
            );
            assert_eq!(
                space::mach_port_destruct(task, name, -1, UPDATED_CONTEXT),
                KERN_SUCCESS
            );
            assert_eq!(
                space::mach_port_get_context(task, name, &mut context),
                KERN_INVALID_NAME
            );
            assert_eq!(context, UPDATED_CONTEXT);
        }
        assert_eq!(
            space::mach_port_deallocate(space::TASK_SELF, task),
            KERN_SUCCESS
        );
        child.stdin.take().unwrap().write_all(&[1]).unwrap();
        assert!(child.wait().unwrap().success());
    }
}
