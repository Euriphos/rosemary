#include <assert.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>

static void send_record(int fd, const unsigned char *payload, size_t count) {
    int32_t pid = getpid();
    struct iovec vec[] = {
        { .iov_base = &pid, .iov_len = sizeof(pid) },
        { .iov_base = (void *)payload, .iov_len = count },
    };
    struct msghdr msg = { .msg_iov = vec, .msg_iovlen = 2 };
    assert(sendmsg(fd, &msg, MSG_DONTWAIT | MSG_NOSIGNAL) == (ssize_t)(sizeof(pid) + count));
}
static void run(int drop_sender) {
    int fd[2];
    assert(socketpair(AF_UNIX, SOCK_DGRAM, 0, fd) == 0);
    const unsigned char metadata[12] = {0, 0, 0, 0, 1};
    const unsigned char held[20] = {0, 0, 0, 0, 17, 0, 34};
    send_record(fd[1], metadata, sizeof(metadata));
    send_record(fd[1], held, sizeof(held));
    if (drop_sender) assert(close(fd[1]) == 0);
    for (int i = 0; i < 4; i++) {
        unsigned char received[4096] = {0}, control[1024] = {0};
        struct iovec vec = { .iov_base = received, .iov_len = sizeof(received) };
        struct msghdr msg = {
            .msg_iov = &vec, .msg_iovlen = 1,
            .msg_control = control, .msg_controllen = sizeof(control)
        };
        errno = 0;
        ssize_t result = recvmsg(fd[0], &msg, MSG_DONTWAIT);
        int error = errno;
        const char *classification = error == EAGAIN ? "EAGAIN" : error == ECONNRESET ? "ECONNRESET" : error == ENOTCONN ? "ENOTCONN" : error == 0 ? "-" : "other";
        printf("sender=%s recvmsg[%d]=%zd errno=%d %s %s\n", drop_sender ? "closed" : "live",
            i, result, error, classification, error ? strerror(error) : "-");
        if (result > 0) {
            int32_t pid = 0;
            memcpy(&pid, received, sizeof(pid));
            assert(pid == getpid());
            assert((i == 0 && result == 16 && !memcmp(received+4, metadata, sizeof(metadata))) ||
                   (i == 1 && result == 24 && !memcmp(received+4, held, sizeof(held))));
        }
    }
    assert(close(fd[0]) == 0);
    if (!drop_sender) assert(close(fd[1]) == 0);
}
int main(void) {
    run(0);
    run(1);
    return 0;
}
