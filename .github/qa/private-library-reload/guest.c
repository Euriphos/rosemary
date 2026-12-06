extern void *dlopen(const char *, int);
extern int dlclose(void *);
extern void *dlsym(void *, const char *);
extern const char *dlerror(void);
extern unsigned _dyld_image_count(void);
extern const char *_dyld_get_image_name(unsigned);
extern const void *_dyld_get_image_header(unsigned);
typedef void (*image_callback)(const void *, long);
extern void _dyld_register_func_for_add_image(image_callback);
extern void _dyld_register_func_for_remove_image(image_callback);
extern int printf(const char *, ...);
extern long write(int, const void *, unsigned long);
extern long read(int, void *, unsigned long);
extern int getpid(void);
extern int fflush(void *);
extern void exit(int);

static int constructors[3], destructors[3], adds, removes, seen_count;
static const void *seen[16];

void reload_event(int version, int opening) {
    if (version < 1 || version > 2) exit(9);
    (opening ? constructors : destructors)[version]++;
}

static int is_reload_path(const char *path) {
    if (!path) return 0;
    const char *leaf = path;
    for (; *path; path++) if (*path == '/') leaf = path + 1;
    const char *expected = "reload-current.dylib";
    while (*leaf && *leaf == *expected) { leaf++; expected++; }
    return *leaf == *expected;
}

static int enumerated(void) {
    int count = 0;
    for (unsigned i = 0; i < _dyld_image_count(); i++)
        count += is_reload_path(_dyld_get_image_name(i));
    return count;
}

static void added(const void *header, long slide) {
    (void)slide;
    if (seen_count == 16) exit(8);
    seen[seen_count++] = header;
    adds++;
}

static void removed(const void *header, long slide) {
    (void)slide;
    for (int i = 0; i < seen_count; i++)
        if (seen[i] == header) { removes++; return; }
}

static void report(const char *stage, int version, int first, int second,
                   const void *code, const void *data, const void *header) {
    printf("stage=%s pid=%d version=%d first=%d second=%d ctor1=%d ctor2=%d dtor1=%d dtor2=%d add=%d remove=%d images=%d code=%p data=%p header=%p\n",
           stage, getpid(), version, first, second, constructors[1], constructors[2],
           destructors[1], destructors[2], adds, removes, enumerated(), code, data, header);
    fflush((void *)0);
    char reply;
    if (read(0, &reply, 1) != 1 || reply != 'x') exit(7);
}

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    _dyld_register_func_for_add_image(added);
    _dyld_register_func_for_remove_image(removed);
    /* Ignore immediate callbacks for the executable and libSystem. */
    adds = removes = seen_count = 0;
    for (int epoch = 1; epoch <= 2; epoch++) {
        void *handle = dlopen(argv[1], 6); /* RTLD_NOW | RTLD_LOCAL */
        if (!handle) { printf("dlopen: %s\n", dlerror()); return 3; }
        int (*version)(void) = dlsym(handle, "reload_version");
        int (*step)(void) = dlsym(handle, "reload_step");
        const void *(*data)(void) = dlsym(handle, "reload_data");
        if (!version || !step || !data) return 4;
        const void *header = 0;
        for (unsigned i = 0; i < _dyld_image_count(); i++)
            if (is_reload_path(_dyld_get_image_name(i))) header = _dyld_get_image_header(i);
        int result = version(), first = step(), second = step();
        const void *state = data();
        report(epoch == 1 ? "open1" : "open2", result, first, second, (const void *)step, state, header);
        if (dlclose(handle)) return 5;
        report(epoch == 1 ? "close1" : "close2", 0, 0, 0, (const void *)step, state, header);
    }
    return 0;
}
