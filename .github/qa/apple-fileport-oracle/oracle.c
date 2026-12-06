#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/event.h>
#include <sys/fileport.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

static void probe(const char *label, int fd) {
    assert(fd >= 0);
    struct stat original;
    assert(fstat(fd, &original) == 0);
    mach_port_t port = MACH_PORT_NULL;
    errno = 0;
    int rc = fileport_makeport(fd, &port);
    int err = errno;
    printf("%s type=%#o makeport_rc=%d errno=%d (%s)", label, original.st_mode & S_IFMT,
        rc, err, err ? strerror(err) : "-");
    if (rc == 0) {
        assert(port != MACH_PORT_NULL);
        errno = 0;
        int dup = fileport_makefd(port);
        err = errno;
        printf(" makefd_ok=%s errno=%d (%s)", dup >= 0 ? "yes" : "no", err, err ? strerror(err) : "-");
        assert(dup >= 0);
        struct stat duplicated;
        assert(fstat(dup, &duplicated) == 0);
        assert(duplicated.st_mode == original.st_mode && duplicated.st_dev == original.st_dev && duplicated.st_ino == original.st_ino);
        if (!strcmp(label, "regular-file")) {
            char byte = 0;
            assert(pwrite(dup, "R", 1, 0) == 1);
            assert(pread(fd, &byte, 1, 0) == 1 && byte == 'R');
        }
        printf(" same-object=yes");
        assert(close(dup) == 0);
        assert(mach_port_deallocate(mach_task_self(), port) == KERN_SUCCESS);
    }
    puts("");
}
int main(void) {
    char tmp[] = "/tmp/rqa-fileport.XXXXXX";
    int regular = mkstemp(tmp);
    assert(regular >= 0 && unlink(tmp) == 0);
    probe("regular-file", regular);
    errno = 0;
    int bad_rc = fileport_makeport(-1, NULL);
    int bad_errno = errno;
    printf("invalid-fd-null-out makeport_rc=%d errno=%d (%s)\n",
        bad_rc, bad_errno, strerror(bad_errno));
    errno = 0;
    int null_rc = fileport_makeport(regular, NULL);
    int null_errno = errno;
    printf("valid-regular-null-out makeport_rc=%d errno=%d (%s)\n",
        null_rc, null_errno, strerror(null_errno));
    assert(close(regular) == 0);
    int pipes[2];
    assert(pipe(pipes) == 0);
    probe("pipe-read", pipes[0]);
    probe("pipe-write", pipes[1]);
    assert(close(pipes[0]) == 0 && close(pipes[1]) == 0);
    int sockets[2];
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, sockets) == 0);
    probe("unix-socket", sockets[0]);
    assert(close(sockets[0]) == 0 && close(sockets[1]) == 0);
    char name[32];
    snprintf(name, sizeof(name), "/rqa-fileport-%d", getpid());
    int shm = shm_open(name, O_CREAT | O_EXCL | O_RDWR, 0600);
    assert(shm >= 0 && shm_unlink(name) == 0 && ftruncate(shm, 4096) == 0);
    probe("unlinked-posix-shm", shm);
    assert(close(shm) == 0);
    int null = open("/dev/null", O_RDWR);
    probe("dev-null", null);
    assert(close(null) == 0);
    int queue = kqueue();
    assert(queue >= 0);
    struct stat status = {0};
    errno = 0;
    int stat_result = fstat(queue, &status);
    int stat_errno = errno;
    mach_port_t queue_port = MACH_PORT_NULL;
    errno = 0;
    int rc = fileport_makeport(queue, &queue_port);
    int err = errno;
    printf("kqueue fstat_rc=%d fstat_errno=%d type=%#o makeport_rc=%d errno=%d (%s)\n",
        stat_result, stat_errno, status.st_mode & S_IFMT, rc, err, err ? strerror(err) : "-");
    if (rc == 0) {
        assert(mach_port_deallocate(mach_task_self(), queue_port) == KERN_SUCCESS);
    }
    assert(close(queue) == 0);
    return 0;
}
