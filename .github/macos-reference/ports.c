#include <mach/mach.h>
#include <sys/event.h>
#include <sys/time.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static int construction(void) {
    const struct { unsigned flags, limit; mach_port_context_t context; } cases[] = {
        {MPO_INSERT_SEND_RIGHT, 1, 0},
        {MPO_QLIMIT | MPO_INSERT_SEND_RIGHT, 1024, 0},
        {MPO_QLIMIT, 1024, 0},
        {MPO_CONTEXT_AS_GUARD | MPO_STRICT | MPO_INSERT_SEND_RIGHT, 0, 0x1234},
    };
    for (unsigned i = 0; i < sizeof(cases) / sizeof(cases[0]); ++i) {
        mach_port_options_t options = {0};
        options.flags = cases[i].flags;
        options.mpl.mpl_qlimit = cases[i].limit;
        mach_port_t task = mach_task_self(), name = MACH_PORT_NULL;
        kern_return_t rc = mach_port_construct(task, &options, cases[i].context, &name);
        printf("flags=0x%x construct=%d", options.flags, rc);
        if (rc == KERN_SUCCESS) {
            mach_port_limits_t limits = {0};
            mach_msg_type_number_t count = MACH_PORT_LIMITS_INFO_COUNT;
            mach_port_context_t context = 0;
            mach_port_urefs_t refs = 0;
            kern_return_t l = mach_port_get_attributes(task, name, MACH_PORT_LIMITS_INFO,
                                                       (mach_port_info_t)&limits, &count);
            kern_return_t c = mach_port_get_context(task, name, &context);
            kern_return_t s = mach_port_get_refs(task, name, MACH_PORT_RIGHT_SEND, &refs);
            printf(" get_limits=%d limit=%u get_context=%d context=0x%llx get_send_refs=%d refs=%u",
                   l, limits.mpl_qlimit, c, (unsigned long long)context, s, refs);
            int delta = options.flags & MPO_INSERT_SEND_RIGHT ? -1 : 0;
            rc = mach_port_destruct(task, name, delta, cases[i].context);
            printf(" destruct=%d", rc);
        }
        putchar('\n');
        fflush(stdout);
    }
    return 0;
}

static int moved_context(void) {
    mach_port_t task = mach_task_self(), box = MACH_PORT_NULL, right = MACH_PORT_NULL;
    kern_return_t rc = mach_port_allocate(task, MACH_PORT_RIGHT_RECEIVE, &box);
    if (rc != KERN_SUCCESS) { printf("mailbox allocation=%d\n", rc); return 1; }
    rc = mach_port_allocate(task, MACH_PORT_RIGHT_RECEIVE, &right);
    if (rc != KERN_SUCCESS) { printf("right allocation=%d\n", rc); return 1; }
    rc = mach_port_set_context(task, right, 0x1234);
    if (rc != KERN_SUCCESS) { printf("set context=%d\n", rc); return 1; }
    struct transfer {
        mach_msg_header_t header;
        mach_msg_body_t body;
        mach_msg_port_descriptor_t descriptor;
    } send = {0};
    send.header.msgh_bits = MACH_MSGH_BITS_COMPLEX | MACH_MSGH_BITS(MACH_MSG_TYPE_MAKE_SEND, 0);
    send.header.msgh_size = sizeof(send);
    send.header.msgh_remote_port = box;
    send.header.msgh_id = 42;
    send.body.msgh_descriptor_count = 1;
    send.descriptor.name = right;
    send.descriptor.disposition = MACH_MSG_TYPE_MOVE_RECEIVE;
    send.descriptor.type = MACH_MSG_PORT_DESCRIPTOR;
    rc = mach_msg(&send.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(send), 0, 0, 1000, 0);
    if (rc != KERN_SUCCESS) { printf("send=%d\n", rc); return 1; }
    struct { struct transfer transfer; mach_msg_max_trailer_t trailer; } received = {0};
    rc = mach_msg(&received.transfer.header, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof(received), box, 1000, 0);
    if (rc != KERN_SUCCESS) { printf("receive=%d\n", rc); return 1; }
    if (received.transfer.header.msgh_id != 42 || received.transfer.body.msgh_descriptor_count != 1) return 2;
    mach_port_context_t after = 0;
    mach_port_t moved = received.transfer.descriptor.name;
    rc = mach_port_get_context(task, moved, &after);
    printf("moved receive right get_context=%d context=0x%llx\n", rc, (unsigned long long)after);
    mach_port_destroy(task, moved);
    mach_port_destroy(task, box);
    return 0;
}

static int empty_set(void) {
    mach_port_t task = mach_task_self(), set = MACH_PORT_NULL;
    int kq = kqueue();
    if (kq == -1) { printf("kqueue errno=%d\n", errno); return 1; }
    kern_return_t rc = mach_port_allocate(task, MACH_PORT_RIGHT_PORT_SET, &set);
    if (rc != KERN_SUCCESS) { printf("port set allocation=%d\n", rc); return 1; }
    struct kevent64_s change = {0}, result = {0};
    change.ident = set;
    change.filter = EVFILT_MACHPORT;
    change.flags = EV_ADD;
    const struct timespec wait = { .tv_sec = 1 };
    int registered = kevent64(kq, &change, 1, NULL, 0, 0, NULL);
    if (registered == -1) { printf("register errno=%d\n", errno); return 1; }
    rc = mach_port_destroy(task, set);
    int n = kevent64(kq, NULL, 0, &result, 1, 0, &wait);
    printf("register=%d destroy=%d events=%d", registered, rc, n);
    if (n > 0) printf(" original_set=%d filter=%d flags=0x%x data=%lld",
                      result.ident == set, result.filter, (unsigned)result.flags, (long long)result.data);
    if (n == -1) printf(" errno=%d", errno);
    putchar('\n');
    close(kq);
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 2) return 64;
    if (strcmp(argv[1], "construction") == 0) return construction();
    if (strcmp(argv[1], "moved-context") == 0) return moved_context();
    if (strcmp(argv[1], "empty-set") == 0) return empty_set();
    return 64;
}
