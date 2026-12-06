#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

static void report(const char *label, const uint32_t *source,
                   unsigned char *destination, int readable) {
    const mach_vm_size_t length = sizeof(*source);
    mach_vm_size_t copied = 99;
    unsigned char before[sizeof(*source)];
    if (readable)
        memcpy(before, destination, sizeof(before));
    kern_return_t result = mach_vm_read_overwrite(
        mach_task_self(), (mach_vm_address_t)(uintptr_t)source, length,
        (mach_vm_address_t)(uintptr_t)destination, &copied);
    printf("%s result=%d (%s) outsize=%" PRIu64, label, result,
           mach_error_string(result), (uint64_t)copied);
    if (readable) {
        uint32_t observed;
        memcpy(&observed, destination, sizeof(observed));
        printf(" before=%02x%02x%02x%02x after=%#" PRIx32 " changed=%d",
               before[0], before[1], before[2], before[3], observed,
               memcmp(before, destination, sizeof(before)) != 0);
    }
    puts("");
}

static void child_probe(void) {
    size_t page = (size_t)getpagesize();
    unsigned char *rw = mmap(NULL, page * 2, PROT_READ | PROT_WRITE,
                             MAP_PRIVATE | MAP_ANON, -1, 0);
    unsigned char *ro = mmap(NULL, page, PROT_READ | PROT_WRITE,
                             MAP_PRIVATE | MAP_ANON, -1, 0);
    unsigned char *gone = mmap(NULL, page, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANON, -1, 0);
    assert(rw != MAP_FAILED && ro != MAP_FAILED && gone != MAP_FAILED);
    memset(rw, 0x77, page * 2);
    memset(ro, 0x55, page);
    assert(mprotect(ro, page, PROT_READ) == 0);
    struct rlimit limit;
    assert(getrlimit(RLIMIT_NOFILE, &limit) == 0);
    if (limit.rlim_cur > 64)
        limit.rlim_cur = 64;
    assert(setrlimit(RLIMIT_NOFILE, &limit) == 0);
    int fillers[64], count = 0;
    for (;;) {
        errno = 0;
        int fd = open("/dev/null", O_RDONLY);
        if (fd < 0) {
            printf("fd exhaustion fillers=%d errno=%d (%s) soft=%" PRIuMAX "\n",
                   count, errno, strerror(errno), (uintmax_t)limit.rlim_cur);
            assert(errno == EMFILE);
            break;
        }
        assert(count < 64);
        fillers[count++] = fd;
    }
    uint32_t src = 0x1234abcd;
    printf("source=%#" PRIx32 " page=%zu\n", src, page);
    report("unaligned valid self-copy at fd limit", &src, rw + 1, 1);
    report("writable page-boundary self-copy at fd limit", &src, rw + page - 2, 1);
    report("read-only ordinary destination", &src, ro + 1, 1);
    assert(munmap(gone, page) == 0);
    report("unmapped ordinary destination", &src, gone, 0);
    assert(munmap(rw, page * 2) == 0 && munmap(ro, page) == 0);
    while (count)
        assert(close(fillers[--count]) == 0);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    struct rlimit before, after;
    assert(getrlimit(RLIMIT_NOFILE, &before) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        child_probe();
        _exit(0);
    }
    int status;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(getrlimit(RLIMIT_NOFILE, &after) == 0);
    assert(before.rlim_cur == after.rlim_cur && before.rlim_max == after.rlim_max);
    printf("parent unchanged soft=%" PRIuMAX " hard=%" PRIuMAX "\n",
           (uintmax_t)after.rlim_cur, (uintmax_t)after.rlim_max);
    return 0;
}
