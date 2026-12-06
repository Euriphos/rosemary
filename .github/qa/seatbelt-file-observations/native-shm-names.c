#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <unistd.h>

struct segment {
    const char *label;
    char name[32];
    int fd;
};

int main(void) {
    struct utsname host;
    if (uname(&host) != 0) {
        perror("uname");
        return 1;
    }
    printf("host=%s release=%s machine=%s\n", host.sysname, host.release, host.machine);

    char prefix[24];
    int prefix_len = snprintf(prefix, sizeof(prefix), "ros%08x%08x", (unsigned)getpid(), arc4random());
    if (prefix_len < 0 || (size_t)prefix_len >= sizeof(prefix)) {
        return 1;
    }

    struct segment objects[] = {
        {"bare", "", -1},
        {"single_slash", "", -1},
        {"double_slash", "", -1},
        {"embedded_slash", "", -1},
        {"leading_and_embedded_slash", "", -1},
    };
    const char *formats[] = {"%s", "/%s", "//%s", "%s/part", "/%s/part"};
    const size_t count = sizeof(objects) / sizeof(objects[0]);
    int status = 0;
    for (size_t i = 0; i < count; ++i) {
        struct segment *segment = &objects[i];
        int len = snprintf(segment->name, sizeof(segment->name), formats[i], prefix);
        if (len < 0 || (size_t)len >= sizeof(segment->name)) {
            status = 1;
            break;
        }
        errno = 0;
        segment->fd = shm_open(segment->name, O_RDWR | O_CREAT | O_EXCL, 0600);
        int error = errno;
        printf("name=%s form=%s create=%d errno=%d\n", segment->name, segment->label, segment->fd, error);
        if (segment->fd < 0) {
            continue;
        }
        if (ftruncate(segment->fd, 4096) != 0) {
            perror("ftruncate");
            status = 1;
            break;
        }
        uint8_t *bytes = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, segment->fd, 0);
        if (bytes == MAP_FAILED) {
            perror("mmap write");
            status = 1;
            break;
        }
        *bytes = (uint8_t)(i + 1);
        munmap(bytes, 4096);
    }

    for (size_t i = 0; i < count; ++i) {
        struct segment *segment = &objects[i];
        if (segment->fd < 0) {
            continue;
        }
        errno = 0;
        int reopened = shm_open(segment->name, O_RDONLY, 0);
        int error = errno;
        int marker = -1;
        if (reopened >= 0) {
            const uint8_t *bytes = mmap(NULL, 4096, PROT_READ, MAP_SHARED, reopened, 0);
            if (bytes != MAP_FAILED) {
                marker = *bytes;
                munmap((void *)bytes, 4096);
            }
            close(reopened);
        }
        printf("form=%s reopen=%d errno=%d marker=%d\n", segment->label, reopened, error, marker);
        if (marker != (int)(i + 1)) {
            status = 1;
        }
    }

    for (size_t i = count; i-- > 0;) {
        struct segment *segment = &objects[i];
        if (segment->fd < 0) {
            continue;
        }
        errno = 0;
        int result = shm_unlink(segment->name);
        int error = errno;
        printf("form=%s unlink=%d errno=%d\n", segment->label, result, error);
        if (result != 0) {
            status = 1;
        }
        close(segment->fd);
    }
    return status;
}
