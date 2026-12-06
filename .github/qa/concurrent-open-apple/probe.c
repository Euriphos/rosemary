#include <assert.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static const char *symbol_name = "rqa_concurrent_open_value_173471";
struct opener {
    const char *name;
    const char *path;
    int flags;
    bool close_only;
    int close_result;
    atomic_bool start;
    atomic_bool attempted;
    atomic_bool finished;
    void *handle;
};

static void *open_worker(void *argument) {
    struct opener *worker = argument;
    while (!atomic_load(&worker->start))
        usleep(1000);
    atomic_store(&worker->attempted, true);
    dlerror();
    if (worker->close_only) {
        worker->close_result = dlclose(worker->handle);
        worker->handle = NULL;
        const char *err = dlerror();
        printf("%s matched dlclose rc=%d error=%s\n",
               worker->name, worker->close_result, err ? err : "-");
    } else {
        worker->handle = dlopen(worker->path, worker->flags);
        const char *err = dlerror();
        printf("%s returned handle=%p error=%s\n",
               worker->name, worker->handle, err ? err : "-");
    }
    atomic_store(&worker->finished, true);
    return NULL;
}

static int inspect(void *handle, const char *label) {
    if (!handle) {
        printf("%s handle=NULL\n", label);
        return -1;
    }
    dlerror();
    int (*fn)(void) = (int (*)(void))dlsym(handle, symbol_name);
    const char *err = dlerror();
    int value = fn ? fn() : -1;
    printf("%s handle=%p symbol=%p value=%d error=%s\n",
           label, handle, (void *)fn, value, err ? err : "-");
    return value;
}

static void close_handle(void *handle, const char *label) {
    if (handle) {
        dlerror();
        int rc = dlclose(handle);
        const char *err = dlerror();
        printf("%s dlclose=%d error=%s\n", label, rc, err ? err : "-");
    }
}

static int concurrent(const char *path, const char *second_path, int second_flags,
                      bool close_other) {
    void *held = NULL;
    if (close_other) {
        held = dlopen(second_path, RTLD_NOW | RTLD_LOCAL);
        assert(held);
        inspect(held, "preheld unrelated image");
    }
    int notice[2], release[2];
    assert(pipe(notice) == 0 && pipe(release) == 0);
    char a[32], b[32];
    snprintf(a, sizeof(a), "%d", notice[1]);
    snprintf(b, sizeof(b), "%d", release[0]);
    assert(setenv("RQA_CONSTRUCTOR_ANNOUNCE_FD", a, 1) == 0);
    assert(setenv("RQA_CONSTRUCTOR_RELEASE_FD", b, 1) == 0);
    struct opener first = {.name = "first opener", .path = path, .flags = RTLD_NOW | RTLD_LOCAL};
    struct opener second = {
        .name = close_other ? "unrelated closer" : "second opener",
        .path = second_path, .flags = second_flags,
        .close_only = close_other, .handle = held,
    };
    printf("second operation=%s flags=%#x same_path=%d\n",
           close_other ? "matched close" : "open", second_flags, !strcmp(path, second_path));
    pthread_t t1, t2;
    assert(pthread_create(&t1, NULL, open_worker, &first) == 0);
    assert(pthread_create(&t2, NULL, open_worker, &second) == 0);
    atomic_store(&first.start, true);
    char marker;
    assert(read(notice[0], &marker, 1) == 1 && marker == 'C');
    puts("first constructor entered and awaiting release");
    atomic_store(&second.start, true);
    while (!atomic_load(&second.attempted))
        usleep(1000);
    // Give the already-active second thread time to enter its dlopen while the
    // first constructor is still blocked; the release never waits on dlopen.
    usleep(250000);
    printf("before constructor release first_finished=%d second_finished=%d\n",
           atomic_load(&first.finished), atomic_load(&second.finished));
    assert(write(release[1], "RR", 2) == 2);
    assert(pthread_join(t1, NULL) == 0 && pthread_join(t2, NULL) == 0);
    if (close_other) {
        printf("after joins matched close rc=%d\n", second.close_result);
    } else {
        printf("after joins both_nonnull=%d same_handle=%d\n",
               first.handle != NULL && second.handle != NULL,
               first.handle != NULL && first.handle == second.handle);
        inspect(second.handle, "second opener after constructor release");
    }
    inspect(first.handle, "first opener after constructor release");
    assert(close(notice[1]) == 0);
    int ctor_count = 1;
    while (read(notice[0], &marker, 1) == 1)
        ctor_count++;
    printf("constructor notifications=%d\n", ctor_count);
    assert(unsetenv("RQA_CONSTRUCTOR_ANNOUNCE_FD") == 0);
    assert(unsetenv("RQA_CONSTRUCTOR_RELEASE_FD") == 0);
    assert(close(notice[0]) == 0);
    assert(close(release[0]) == 0 && close(release[1]) == 0);
    if (!close_other)
        close_handle(second.handle, "second opener");
    close_handle(first.handle, "first opener");
    return 0;
}

static void *open_path(const char *path, const char *label) {
    dlerror();
    void *handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    const char *err = dlerror();
    printf("%s path=%s handle=%p error=%s\n",
           label, path, handle, err ? err : "-");
    return handle;
}

static int self_open(const char *path) {
    assert(setenv("RQA_SELF_REOPEN_PATH", path, 1) == 0);
    void *root = open_path(path, "root self-open fixture");
    inspect(root, "root after self-opening constructor");
    assert(unsetenv("RQA_SELF_REOPEN_PATH") == 0);
    close_handle(root, "root self-open fixture");
    return 0;
}

static int replacement(const char *path, const char *next) {
    void *first = open_path(path, "before replacement");
    assert(first);
    inspect(first, "first mapped version");
    assert(rename(next, path) == 0);
    puts("ordinary atomic rename of replacement complete while first handle held");
    void *second = open_path(path, "same pathname after replacement");
    printf("second open nonnull=%d same_handle=%d\n",
           second != NULL, second != NULL && second == first);
    inspect(first, "original live handle before close");
    inspect(second, "new open handle before close");
    close_handle(second, "second open");
    close_handle(first, "first open");
    void *third = open_path(path, "fresh open after closing both");
    inspect(third, "fresh open value");
    close_handle(third, "fresh open");
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    // Only the fixture's own process; no need to wait indefinitely if setup fails.
    alarm(20);
    if (argc == 3 && !strcmp(argv[1], "concurrent"))
        return concurrent(argv[2], argv[2], RTLD_NOW | RTLD_LOCAL, false);
    if (argc == 4 && (!strcmp(argv[1], "dependency") || !strcmp(argv[1], "unrelated")))
        return concurrent(argv[2], argv[3], RTLD_NOW | RTLD_LOCAL, false);
    if (argc == 3 && !strcmp(argv[1], "noload"))
        return concurrent(argv[2], argv[2], RTLD_NOW | RTLD_LOCAL | RTLD_NOLOAD, false);
    if (argc == 4 && !strcmp(argv[1], "close-unrelated"))
        return concurrent(argv[2], argv[3], RTLD_NOW | RTLD_LOCAL, true);
    if (argc == 3 && !strcmp(argv[1], "self-open"))
        return self_open(argv[2]);
    if (argc == 4 && !strcmp(argv[1], "replacement"))
        return replacement(argv[2], argv[3]);
    return 2;
}
