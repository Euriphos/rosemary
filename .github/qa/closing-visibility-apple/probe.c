#include <assert.h>
#include <dlfcn.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char *parent_path;
static const char *leaf_path;
static void *closing_handle;
static unsigned callback_count;

static const struct mach_header *present(const char *path) {
    char target[PATH_MAX], candidate[PATH_MAX];
    assert(realpath(path, target));
    uint32_t count = _dyld_image_count();
    for (uint32_t i = 0; i < count; i++) {
        const char *name = _dyld_get_image_name(i);
        if (name && realpath(name, candidate) && !strcmp(candidate, target))
            return _dyld_get_image_header(i);
    }
    return NULL;
}

static void symbol(void *handle, const char *scope, const char *name) {
    dlerror();
    void *address = dlsym(handle, name);
    const char *error = dlerror();
    printf("scope=%s symbol=%s found=%d address=%p error=%s\n",
           scope, name, address != NULL, address, error ? error : "-");
}

static void observe(const char *stage, int include_handle) {
    printf("stage=%s parent_header=%p leaf_header=%p image_count=%u\n",
           stage, (const void *)present(parent_path), (const void *)present(leaf_path),
           _dyld_image_count());
    if (include_handle)
        symbol(closing_handle, "current parent handle", "rqa_closing_parent_probe_947926");
    symbol(RTLD_DEFAULT, "RTLD_DEFAULT", "rqa_closing_leaf_probe_947926");
}

static void observer(void) {
    callback_count++;
    assert(closing_handle);
    observe("inside parent destructor during dlclose", 1);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    assert(argc == 3);
    parent_path = argv[1];
    leaf_path = argv[2];
    assert(!present(parent_path) && !present(leaf_path));
    observe("before parent dlopen", 0);
    closing_handle = dlopen(parent_path, RTLD_NOW | RTLD_LOCAL);
    if (!closing_handle) {
        fprintf(stderr, "parent dlopen failed: %s\n", dlerror());
        return 2;
    }
    int (*function)(void) = (int (*)(void))dlsym(closing_handle, "rqa_closing_parent_probe_947926");
    void (*set_observer)(void (*)(void)) =
        (void (*)(void (*)(void)))dlsym(closing_handle, "rqa_closing_set_observer_947926");
    assert(function && set_observer && function() == 74);
    set_observer(observer);
    assert(present(parent_path) && present(leaf_path));
    observe("before parent dlclose", 1);
    int rc = dlclose(closing_handle);
    closing_handle = NULL;
    const char *error = dlerror();
    printf("dlclose rc=%d error=%s destructor_callbacks=%u\n",
           rc, error ? error : "-", callback_count);
    observe("after parent dlclose", 0);
    return 0;
}
