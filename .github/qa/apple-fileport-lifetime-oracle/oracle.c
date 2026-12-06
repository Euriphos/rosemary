#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <mach/mach.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fileport.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static void describe(const char *label, int fd) {
    struct stat st = {0};
    errno = 0;
    int rc = fstat(fd, &st);
    int err = errno;
    printf("%s fd=%d fstat_rc=%d errno=%d dev=%" PRIuMAX
           " inode=%" PRIuMAX " type=%#o fdflags=%#x statusflags=%#x\n",
           label, fd, rc, err, (uintmax_t) st.st_dev,
           (uintmax_t) st.st_ino, st.st_mode & S_IFMT,
           fcntl(fd, F_GETFD), fcntl(fd, F_GETFL));
    assert(rc == 0);
}

static mach_port_t makeport(const char *label, int fd) {
    mach_port_t port = MACH_PORT_NULL;
    errno = 0;
    int rc = fileport_makeport(fd, &port);
    int err = errno;
    printf("%s makeport_fd=%d rc=%d errno=%d (%s) port=%#x\n",
           label, fd, rc, err, err ? strerror(err) : "-", port);
    assert(rc == 0 && MACH_PORT_VALID(port));
    return port;
}

static int makefd(const char *label, mach_port_t port) {
    errno = 0;
    int fd = fileport_makefd(port);
    int err = errno;
    int fdflags = fd >= 0 ? fcntl(fd, F_GETFD) : -1;
    printf("%s makefd_port=%#x fd=%d errno=%d (%s) CLOEXEC=%d fdflags=%#x\n",
           label, port, fd, err, err ? strerror(err) : "-",
           fd >= 0 ? !!(fdflags & FD_CLOEXEC) : -1, fdflags);
    return fd;
}

static void deallocate(mach_port_t port) {
    assert(mach_port_deallocate(mach_task_self(), port) == KERN_SUCCESS);
}

static int regular_file(void) {
    char name[] = "/tmp/rqa-fileport-ceiling.XXXXXX";
    int fd = mkstemp(name);
    assert(fd >= 0 && unlink(name) == 0);
    return fd;
}

static void limit_child(void) {
    struct rlimit limit;
    assert(getrlimit(RLIMIT_NOFILE, &limit) == 0);
    printf("ceiling child original soft=%" PRIuMAX " hard=%" PRIuMAX "\n",
           (uintmax_t) limit.rlim_cur, (uintmax_t) limit.rlim_max);
    if (limit.rlim_cur > 64)
        limit.rlim_cur = 64;
    assert(setrlimit(RLIMIT_NOFILE, &limit) == 0);
    assert(getrlimit(RLIMIT_NOFILE, &limit) == 0);
    printf("ceiling child applied soft=%" PRIuMAX " hard=%" PRIuMAX "\n",
           (uintmax_t) limit.rlim_cur, (uintmax_t) limit.rlim_max);
    int regular = regular_file();
    int pipes[2];
    assert(pipe(pipes) == 0);
    describe("ceiling regular original", regular);
    describe("ceiling pipe read original", pipes[0]);
    describe("ceiling pipe write original", pipes[1]);
    int filled[64], count = 0;
    for (;;) {
        errno = 0;
        int fd = open("/dev/null", O_RDONLY);
        if (fd < 0) {
            int err = errno;
            printf("ceiling table full fillers=%d open_rc=%d errno=%d (%s)\n",
                   count, fd, err, strerror(err));
            assert(err == EMFILE);
            break;
        }
        assert(count < 64);
        filled[count++] = fd;
    }
    assert(count > 0);
    mach_port_t regular_port = makeport("ceiling regular full", regular);
    mach_port_t pipe_port = makeport("ceiling pipe full", pipes[0]);
    int reg_full = makefd("ceiling regular full", regular_port);
    if (reg_full >= 0)
        assert(close(reg_full) == 0);
    int pipe_full = makefd("ceiling pipe full", pipe_port);
    if (pipe_full >= 0)
        assert(close(pipe_full) == 0);
    int freed = filled[--count];
    assert(close(freed) == 0);
    printf("ceiling freed fd=%d\n", freed);
    int reg_again = makefd("ceiling regular after free", regular_port);
    assert(reg_again >= 0);
    describe("ceiling regular re-created", reg_again);
    assert(pwrite(reg_again, "F", 1, 0) == 1);
    char c = 0;
    assert(pread(regular, &c, 1, 0) == 1 && c == 'F');
    assert(close(reg_again) == 0);
    int pipe_again = makefd("ceiling pipe after free", pipe_port);
    assert(pipe_again >= 0);
    describe("ceiling pipe read re-created", pipe_again);
    assert(write(pipes[1], "P", 1) == 1);
    assert(read(pipe_again, &c, 1) == 1 && c == 'P');
    assert(close(pipe_again) == 0);
    deallocate(regular_port);
    deallocate(pipe_port);
    while (count)
        assert(close(filled[--count]) == 0);
    assert(close(regular) == 0 && close(pipes[0]) == 0 && close(pipes[1]) == 0);
    puts("ceiling ownership checks passed");
}

struct packet {
    mach_msg_header_t header;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t port;
};
struct received {
    struct packet packet;
    mach_msg_max_trailer_t trailer;
};

static mach_port_t copy_send(mach_port_t mailbox, mach_port_t port) {
    struct packet msg = {
        .header = {
            .msgh_bits = MACH_MSGH_BITS_COMPLEX |
                         MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0),
            .msgh_size = sizeof(msg),
            .msgh_remote_port = mailbox,
            .msgh_local_port = MACH_PORT_NULL,
            .msgh_id = 100,
        },
        .body = {.msgh_descriptor_count = 1},
        .port = {
            .name = port,
            .disposition = MACH_MSG_TYPE_COPY_SEND,
            .type = MACH_MSG_PORT_DESCRIPTOR,
        },
    };
    assert(mach_msg(&msg.header, MACH_SEND_MSG, sizeof(msg), 0,
                    MACH_PORT_NULL, MACH_MSG_TIMEOUT_NONE,
                    MACH_PORT_NULL) == MACH_MSG_SUCCESS);
    struct received in = {0};
    assert(mach_msg(&in.packet.header, MACH_RCV_MSG, 0, sizeof(in),
                    mailbox, MACH_MSG_TIMEOUT_NONE,
                    MACH_PORT_NULL) == MACH_MSG_SUCCESS);
    assert(in.packet.header.msgh_id == 100);
    assert(in.packet.header.msgh_bits & MACH_MSGH_BITS_COMPLEX);
    assert(in.packet.body.msgh_descriptor_count == 1);
    assert(in.packet.port.type == MACH_MSG_PORT_DESCRIPTOR);
    assert(MACH_PORT_VALID(in.packet.port.name));
    return in.packet.port.name;
}

static unsigned send_refs(mach_port_t port) {
    mach_port_urefs_t refs = 0;
    assert(mach_port_get_refs(mach_task_self(), port, MACH_PORT_RIGHT_SEND,
                              &refs) == KERN_SUCCESS);
    return refs;
}

enum kind { SHM, PIPE, SOCKET };

static void observe_copy(const char *label, int fd, int peer, enum kind kind) {
    printf("=== %s ===\n", label);
    describe("original descriptor", fd);
    if (peer >= 0)
        describe("peer descriptor", peer);
    int duplicate = dup(fd);
    assert(duplicate >= 0);
    describe("dup of original descriptor", duplicate);
    mach_port_t p = makeport("original fileport", fd);
    mach_port_t p_again = makeport("same fd again", fd);
    mach_port_t p_dup = makeport("duplicate fd", duplicate);
    printf("makeport identities original=%#x repeat=%#x dup=%#x same_repeat=%d same_dup=%d\n",
           p, p_again, p_dup, p == p_again, p == p_dup);
    deallocate(p_again);
    deallocate(p_dup);

    mach_port_t mailbox = MACH_PORT_NULL;
    assert(mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE,
                              &mailbox) == KERN_SUCCESS);
    assert(mach_port_insert_right(mach_task_self(), mailbox, mailbox,
                                  MACH_MSG_TYPE_MAKE_SEND) == KERN_SUCCESS);
    unsigned before = send_refs(p);
    mach_port_t first = copy_send(mailbox, p);
    unsigned after_first = send_refs(p);
    mach_port_t second = copy_send(mailbox, p);
    unsigned after_second = send_refs(p);
    printf("COPY_SEND original=%#x first=%#x second=%#x same_original_first=%d "
           "same_original_second=%d same_received=%d refs_before=%u refs_first=%u refs_second=%u\n",
           p, first, second, p == first, p == second, first == second,
           before, after_first, after_second);
    int a = makefd("from original send right", p);
    int b = makefd("from first COPY_SEND", first);
    int c = makefd("from second COPY_SEND", second);
    assert(a >= 0 && b >= 0 && c >= 0);
    describe("original fileport fd", a);
    describe("first copy fd", b);
    describe("second copy fd", c);
    assert(close(a) == 0);
    assert(close(duplicate) == 0);
    assert(close(fd) == 0);
    deallocate(p);
    deallocate(first);

    if (kind == SHM) {
        void *from_b = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, b, 0);
        void *from_c = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, c, 0);
        assert(from_b != MAP_FAILED && from_c != MAP_FAILED);
        ((char *)from_b)[0] = 'S';
        assert(((char *)from_c)[0] == 'S');
        ((char *)from_c)[1] = 'T';
        assert(((char *)from_b)[1] == 'T');
        assert(munmap(from_b, 4096) == 0 && munmap(from_c, 4096) == 0);
        puts("shared mapping read/write ownership verified after closing original descriptor and rights");
    } else if (kind == PIPE) {
        char byte = 0;
        assert(write(peer, "AB", 2) == 2);
        assert(read(b, &byte, 1) == 1 && byte == 'A');
        assert(read(c, &byte, 1) == 1 && byte == 'B');
        puts("pipe consumers share read endpoint after closing original descriptor and rights");
    } else {
        char byte = 0;
        assert(write(peer, "C", 1) == 1);
        assert(read(b, &byte, 1) == 1 && byte == 'C');
        assert(write(c, "D", 1) == 1);
        assert(read(peer, &byte, 1) == 1 && byte == 'D');
        puts("socket copies retain bidirectional endpoint after closing original descriptor and rights");
    }
    assert(close(b) == 0 && close(c) == 0);
    // The final send right itself still owns the file description.
    int final = makefd("last send right after descriptors closed", second);
    assert(final >= 0);
    describe("last send right fd", final);
    assert(close(final) == 0);
    deallocate(second);
    deallocate(mailbox);
    assert(mach_port_mod_refs(mach_task_self(), mailbox, MACH_PORT_RIGHT_RECEIVE, -1) == KERN_SUCCESS);
    if (peer >= 0)
        assert(close(peer) == 0);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    struct rlimit parent_before, parent_after;
    assert(getrlimit(RLIMIT_NOFILE, &parent_before) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        limit_child();
        _exit(0);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(getrlimit(RLIMIT_NOFILE, &parent_after) == 0);
    assert(parent_before.rlim_cur == parent_after.rlim_cur &&
           parent_before.rlim_max == parent_after.rlim_max);
    printf("ceiling child isolated parent soft=%" PRIuMAX " hard=%" PRIuMAX "\n",
           (uintmax_t) parent_after.rlim_cur, (uintmax_t) parent_after.rlim_max);

    char name[32];
    snprintf(name, sizeof(name), "/rqa-fileport-copy-%d", getpid());
    int shm = shm_open(name, O_CREAT | O_EXCL | O_RDWR, 0600);
    assert(shm >= 0 && shm_unlink(name) == 0 && ftruncate(shm, 4096) == 0);
    observe_copy("unlinked POSIX shm", shm, -1, SHM);
    int pipes[2];
    assert(pipe(pipes) == 0);
    observe_copy("pipe read endpoint", pipes[0], pipes[1], PIPE);
    int sockets[2];
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, sockets) == 0);
    observe_copy("UNIX socket", sockets[0], sockets[1], SOCKET);
    return 0;
}
