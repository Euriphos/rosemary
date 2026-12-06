#define OPEN_MODE (2 | 4)
extern void *dlopen(const char *, int);
extern int dlclose(void *);
extern void *dlsym(void *, const char *);
extern int fork(void);
extern int waitpid(int, int *, int);
extern void _exit(int) __attribute__((noreturn));
extern int pipe(int *);
extern long read(int, void *, unsigned long);
extern long write(int, const void *, unsigned long);
extern int pthread_create(void **, const void *, void *(*)(void *), void *);
extern int pthread_join(void *, void **);
extern int pthread_setname_np(const char *);
extern int usleep(unsigned);
extern int printf(const char *, ...);

static int entered[2], release[2], nested, calls;
static const char *hold_name, *independent_name;
static int child_result;

static void child_load(void) {
    void *lib = dlopen(independent_name, OPEN_MODE);
    if (!lib) _exit(20);
    int (*value)(void) = dlsym(lib, "loader_fork_independent_value");
    if (!value || value() != 29 || dlclose(lib)) _exit(21);
    _exit(0);
}

static int fork_and_load(void) {
    int pid = fork();
    if (pid == 0) child_load();
    int status = -1;
    return pid > 0 && waitpid(pid, &status, 0) == pid && status == 0;
}

void holding_constructor(void) {
    ++calls;
    if (nested) {
        child_result = fork_and_load();
    } else {
        char value = 'a';
        if (write(entered[1], &value, 1) != 1) _exit(22);
        if (read(release[0], &value, 1) != 1) _exit(23);
        if (pthread_setname_np("loader-ctor")) _exit(24);
    }
}

static void *load_on_thread(void *arg) {
    return dlopen(hold_name, OPEN_MODE);
}

static void *release_on_thread(void *arg) {
    char value = 'b';
    if (usleep(250000) || write(release[1], &value, 1) != 1) _exit(25);
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 4) return 2;
    nested = argv[1][0] == 'n';
    hold_name = argv[2];
    independent_name = argv[3];
    void *held = 0;
    if (nested) {
        held = dlopen(hold_name, OPEN_MODE);
    } else {
        if (pipe(entered) || pipe(release)) return 3;
        void *holder = 0, *releaser = 0;
        if (pthread_create(&holder, 0, load_on_thread, 0)) return 4;
        char value;
        if (read(entered[0], &value, 1) != 1) return 5;
        if (pthread_create(&releaser, 0, release_on_thread, 0)) return 6;
        child_result = fork_and_load();
        if (pthread_join(releaser, 0) || pthread_join(holder, &held)) return 7;
    }
    if (!held || calls != 1 || !child_result || dlclose(held)) return 8;
    printf("fork %s: child loaded and closed a dylib\n", nested ? "nested" : "foreign");
    return 0;
}
