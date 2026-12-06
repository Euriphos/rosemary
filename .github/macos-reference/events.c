#include <mach/mach.h>
#include <sys/event.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <unistd.h>

struct note { int filter; unsigned flags, fflags; uint64_t ident, udata; int64_t data; };
struct probe { int modern, fd; mach_port_t set, port; };

static int query(struct probe *p, const unsigned *change_flags, struct note *output) {
    const struct timespec zero = {0};
    int n = 0;
    if (p->modern) {
        struct kevent64_s in = {0}, out = {0};
        if (change_flags) {
            EV_SET64(&in, p->set, EVFILT_MACHPORT, *change_flags, 0, 0, 123, 0, 0);
        }
        n = kevent64(p->fd, change_flags ? &in : NULL, !!change_flags, output ? &out : NULL,
                     !!output, 0, &zero);
        if (n == 1) *output = (struct note){out.filter, out.flags, out.fflags, out.ident, out.udata, out.data};
    } else {
        struct kevent in = {0}, out = {0};
        if (change_flags) {
            EV_SET(&in, p->set, EVFILT_MACHPORT, *change_flags, 0, 0, (void *)(uintptr_t)123);
        }
        n = kevent(p->fd, change_flags ? &in : NULL, !!change_flags, output ? &out : NULL, !!output, &zero);
        if (n == 1) *output = (struct note){out.filter, out.flags, out.fflags, out.ident, (uintptr_t)out.udata, out.data};
    }
    return n;
}

static int capture(struct probe *p, const char *phase, const unsigned *change, int output) {
    struct note result = {0};
    int n = query(p, change, output ? &result : NULL);
    printf(" %s=%d", phase, n);
    if (n < 0) printf("(errno=%d)", errno);
    if (n > 0) {
        const char *data = result.data == 0 ? "zero" : result.data == p->port ? "member" : "other";
        printf("(f=%04x,ff=%x,t=%d,i=%d,u=%llu,d=%s", result.flags, result.fflags,
               result.filter, result.ident == p->set, (unsigned long long)result.udata, data);
        if (result.flags & EV_ERROR) printf(":%lld", (long long)result.data);
        putchar(')');
    }
    return n;
}

static int ready(mach_port_t port) {
    mach_msg_header_t msg = {0};
    msg.msgh_remote_port = port;
    msg.msgh_size = sizeof(msg);
    msg.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_MAKE_SEND, 0);
    msg.msgh_id = 17;
    return mach_msg(&msg, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(msg), 0, 0, 100, 0);
}

static void probe(int modern, unsigned flags, int terminal, unsigned update) {
    struct probe p = {.modern = modern, .fd = kqueue()};
    mach_port_t task = mach_task_self();
    printf("%s %s initial=%04x update=%04x", modern ? "64" : "classic", terminal ? "terminal" : "ready", flags, update);
    if (p.fd < 0 || mach_port_allocate(task, MACH_PORT_RIGHT_PORT_SET, &p.set) ||
        mach_port_allocate(task, MACH_PORT_RIGHT_RECEIVE, &p.port) ||
        mach_port_insert_member(task, p.port, p.set)) {
        puts(" setup failed");
        return;
    }
    int result = capture(&p, "register", &flags, (flags & EV_RECEIPT) != 0);
    if (result >= 0) {
        if (terminal) printf(" destroy=%d", mach_port_destroy(task, p.set));
        else printf(" send=%d", ready(p.port));
        if (flags & EV_DISABLE) capture(&p, "disabled", NULL, 1);
        unsigned specific = flags & EV_UDATA_SPECIFIC;
        if (update) {
            unsigned touch = update | specific;
            capture(&p, "touch", &touch, 0);
        }
        capture(&p, "event", NULL, 1);
        if (terminal && (flags & EV_VANISHED)) {
            capture(&p, "next", NULL, 1);
            unsigned enable = EV_ENABLE | specific;
            capture(&p, "reenable", &enable, 0);
            capture(&p, "ack", NULL, 1);
        }
    }
    putchar('\n');
    close(p.fd);
    if (!terminal || result < 0) mach_port_destroy(task, p.set);
    mach_port_destroy(task, p.port);
}

int main(void) {
    const struct { unsigned flags, update; } variants[] = {
        {EV_ADD, 0}, {EV_ADD | EV_CLEAR, 0}, {EV_ADD | EV_DISPATCH, 0},
        {EV_ADD | EV_DISPATCH2, 0}, {EV_ADD | EV_DISPATCH2 | EV_VANISHED, 0},
        {EV_ADD | EV_ONESHOT, 0}, {EV_ADD | EV_RECEIPT, 0},
        {EV_ADD | EV_DISABLE, EV_ENABLE},
        {EV_ADD | EV_DISPATCH2 | EV_VANISHED | EV_DISABLE, EV_ENABLE},
        {EV_ADD, EV_ENABLE}, {EV_ADD, EV_ADD | EV_CLEAR | EV_ONESHOT},
    };
    for (int modern = 0; modern <= 1; ++modern) {
        for (unsigned i = 0; i < sizeof(variants) / sizeof(variants[0]); ++i) {
            for (int terminal = 0; terminal <= 1; ++terminal)
                probe(modern, variants[i].flags, terminal, variants[i].update);
        }
    }
    return 0;
}
