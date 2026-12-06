#include <assert.h>
#include <stdlib.h>
#include <unistd.h>

#ifndef GENERATION
#define GENERATION 101
#endif

__attribute__((constructor))
static void synchronize_constructor(void) {
    const char *announce = getenv("RQA_CONSTRUCTOR_ANNOUNCE_FD");
    const char *release = getenv("RQA_CONSTRUCTOR_RELEASE_FD");
    if (announce && release) {
        int announce_fd = atoi(announce);
        int release_fd = atoi(release);
        assert(write(announce_fd, "C", 1) == 1);
        char byte;
        assert(read(release_fd, &byte, 1) == 1 && byte == 'R');
    }
}

int rqa_concurrent_open_value_173471(void) {
    return GENERATION;
}
