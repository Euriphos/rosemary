#include <assert.h>
#include <mach/mach.h>
#include <mach/mach_error.h>
#include <mach/mach_port.h>
#include <mach/message.h>
#include <mach/notify.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static mach_port_t space;
static void check(kern_return_t kr, const char *what) {
    if (kr != KERN_SUCCESS) {
        fprintf(stderr, "%s: %d (%s)\n", what, kr, mach_error_string(kr));
        exit(1);
    }
}
static mach_port_t receive_right(void) {
    mach_port_t p;
    check(mach_port_allocate(space, MACH_PORT_RIGHT_RECEIVE, &p), "allocate receive");
    return p;
}
static void add_send(mach_port_t p) {
    check(mach_port_insert_right(space, p, p, MACH_MSG_TYPE_MAKE_SEND), "make send right");
}
static mach_port_t queued_notification(void) {
    mach_port_t monitored = receive_right();
    mach_port_t notify = receive_right();
    add_send(monitored);
    mach_port_t previous = MACH_PORT_NULL;
    check(mach_port_request_notification(space, monitored, MACH_NOTIFY_NO_SENDERS,
        1, notify, MACH_MSG_TYPE_MAKE_SEND_ONCE, &previous), "request notification");
    assert(previous == MACH_PORT_NULL);
    check(mach_port_deallocate(space, monitored), "drop last send right");
    // An oversized receive leaves the real kernel notification queued.
    mach_msg_header_t peek = {0};
    mach_msg_return_t result = mach_msg(&peek, MACH_RCV_MSG | MACH_RCV_LARGE | MACH_RCV_TIMEOUT,
        0, sizeof(peek), notify, 1000, MACH_PORT_NULL);
    assert(result == MACH_RCV_TOO_LARGE);
    return notify;
}
typedef struct {
    mach_msg_header_t header;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t port;
} transfer_t;
static transfer_t transfer(mach_port_t destination, mach_port_t moved) {
    transfer_t msg = {0};
    msg.header.msgh_bits = MACH_MSGH_BITS_COMPLEX | MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0);
    msg.header.msgh_size = sizeof(msg);
    msg.header.msgh_remote_port = destination;
    msg.header.msgh_id = 1337;
    msg.body.msgh_descriptor_count = 1;
    msg.port.name = moved;
    msg.port.disposition = MACH_MSG_TYPE_MOVE_RECEIVE;
    msg.port.type = MACH_MSG_PORT_DESCRIPTOR;
    return msg;
}
static void send_move(mach_port_t destination, mach_port_t moved) {
    transfer_t tx = transfer(destination, moved);
    check(mach_msg(&tx.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(tx), 0,
                   MACH_PORT_NULL, 1000, MACH_PORT_NULL), "send move-receive descriptor");
}
static mach_port_t take_move(mach_port_t destination) {
    union { transfer_t message; unsigned char bytes[1024]; } received = {0};
    check(mach_msg(&received.message.header, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof(received),
                   destination, 1000, MACH_PORT_NULL), "receive moved right");
    assert(received.message.header.msgh_id == 1337);
    assert(received.message.body.msgh_descriptor_count == 1);
    assert(received.message.port.disposition == MACH_MSG_TYPE_PORT_RECEIVE);
    assert(received.message.port.type == MACH_MSG_PORT_DESCRIPTOR);
    return received.message.port.name;
}
static void consume_notification(mach_port_t p, const char *label) {
    union { mach_msg_header_t header; unsigned char bytes[1024]; } buffer = {0};
    mach_msg_option_t options = MACH_RCV_MSG | MACH_RCV_TIMEOUT |
        MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0) |
        MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT);
    check(mach_msg(&buffer.header, options, 0, sizeof(buffer), p, 1000, MACH_PORT_NULL),
          "receive kernel notification");
    mach_no_senders_notification_t *msg = (void *)&buffer;
    assert(msg->not_header.msgh_id == MACH_NOTIFY_NO_SENDERS);
    assert(msg->not_count == 1);
    size_t offset = (msg->not_header.msgh_size + 3u) & ~3u;
    mach_msg_audit_trailer_t *trailer = (void *)(buffer.bytes + offset);
    assert(offset + sizeof(*trailer) <= sizeof(buffer));
    assert(trailer->msgh_trailer_type == MACH_MSG_TRAILER_FORMAT_0);
    assert(trailer->msgh_trailer_size >= sizeof(*trailer));
    printf("%s: id=%d count=%u security=[%u,%u] audit=[", label, msg->not_header.msgh_id,
           msg->not_count, trailer->msgh_sender.val[0], trailer->msgh_sender.val[1]);
    assert(trailer->msgh_sender.val[0] == 0 && trailer->msgh_sender.val[1] == 1);
    for (int i = 0; i < 8; i++) {
        printf("%s%u", i ? "," : "", trailer->msgh_audit.val[i]);
        assert(trailer->msgh_audit.val[i] == 0);
    }
    puts("]");
}
int main(void) {
    space = mach_task_self();
    mach_port_t destination = receive_right();
    add_send(destination);
    transfer_t tx = transfer(destination, queued_notification());
    check(mach_msg(&tx.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(tx), 0,
                   MACH_PORT_NULL, 1000, MACH_PORT_NULL), "send move-receive descriptor");
    union { transfer_t message; unsigned char bytes[1024]; } received = {0};
    check(mach_msg(&received.message.header, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof(received),
                   destination, 1000, MACH_PORT_NULL), "receive moved right");
    assert(received.message.header.msgh_id == 1337);
    assert(received.message.body.msgh_descriptor_count == 1);
    assert(received.message.port.disposition == MACH_MSG_TYPE_PORT_RECEIVE);
    assert(received.message.port.type == MACH_MSG_PORT_DESCRIPTOR);
    consume_notification(received.message.port.name, "successful MOVE_RECEIVE");

    mach_port_t full = receive_right();
    add_send(full);
    mach_port_limits_t limits = {.mpl_qlimit = 1};
    check(mach_port_set_attributes(space, full, MACH_PORT_LIMITS_INFO,
        (mach_port_info_t)&limits, MACH_PORT_LIMITS_INFO_COUNT), "set queue limit");
    mach_msg_header_t filler = {
        .msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0),
        .msgh_size = sizeof(filler), .msgh_remote_port = full, .msgh_id = 1338
    };
    check(mach_msg(&filler, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(filler), 0,
                   MACH_PORT_NULL, 1000, MACH_PORT_NULL), "fill queue");
    tx = transfer(full, queued_notification());
    mach_msg_return_t result = mach_msg(&tx.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(tx), 0,
                                       MACH_PORT_NULL, 0, MACH_PORT_NULL);
    assert(result == MACH_SEND_TIMED_OUT);
    mach_port_type_t type = 0;
    check(mach_port_type(space, tx.port.name, &type), "check rollback receive right");
    assert(type & MACH_PORT_TYPE_RECEIVE);
    consume_notification(tx.port.name, "failed MOVE_RECEIVE rollback");

    mach_port_t outer = receive_right();
    mach_port_t mailbox = receive_right();
    add_send(outer);
    add_send(mailbox);
    mach_port_t notify_in_transit = queued_notification();
    send_move(outer, mailbox);
    // The mailbox receive right is already in transit, but its existing send
    // right can receive another legitimate sent message before adoption.
    send_move(mailbox, notify_in_transit);
    mach_port_t adopted_mailbox = take_move(outer);
    mach_port_t adopted_notify = take_move(adopted_mailbox);
    consume_notification(adopted_notify, "reverse-order local transit");

    mach_port_t post_move_monitored = receive_right();
    mach_port_t post_move_notify = receive_right();
    mach_port_t post_move_mailbox = receive_right();
    add_send(post_move_monitored);
    add_send(post_move_mailbox);
    mach_port_t previous = MACH_PORT_NULL;
    check(mach_port_request_notification(space, post_move_monitored, MACH_NOTIFY_NO_SENDERS,
        1, post_move_notify, MACH_MSG_TYPE_MAKE_SEND_ONCE, &previous), "request notification");
    assert(previous == MACH_PORT_NULL);
    send_move(post_move_mailbox, post_move_notify);
    // Deallocation sends the genuine notification before we adopt its
    // existing receive right from the outer mailbox.
    check(mach_port_deallocate(space, post_move_monitored), "drop last send right while notify in transit");
    consume_notification(take_move(post_move_mailbox), "generated during receive-right transit");
    return 0;
}
