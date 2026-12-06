#include <assert.h>
#include <dlfcn.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char *leaf_symbol = "rqa_unique_nsaddimage_leaf_632831";
static const char *parent_symbol = "rqa_unique_nsaddimage_parent_632831";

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
    printf("scope=%s symbol=%s address=%p error=%s\n",
           scope, name, address, error ? error : "-");
}

static void observe(const char *stage, const char *parent, const char *leaf) {
    printf("stage=%s parent_header=%p leaf_header=%p image_count=%u\n",
           stage, (const void *)present(parent), (const void *)present(leaf),
           _dyld_image_count());
    symbol(RTLD_DEFAULT, "RTLD_DEFAULT", leaf_symbol);
    symbol(RTLD_DEFAULT, "RTLD_DEFAULT", parent_symbol);
}

static void *open(const char *path, int flags, const char *label) {
    dlerror();
    void *handle = dlopen(path, flags);
    const char *error = dlerror();
    printf("%s path=%s flags=%#x handle=%p error=%s\n",
           label, path, flags, handle, error ? error : "-");
    return handle;
}

static void close_handle(void *handle, const char *label) {
    if (handle) {
        dlerror();
        int rc = dlclose(handle);
        const char *error = dlerror();
        printf("%s dlclose_rc=%d error=%s\n", label, rc,
               error ? error : "-");
    }
}

static void check_parent(void *handle) {
    int (*function)(void) = (int (*)(void))dlsym(handle, parent_symbol);
    assert(function && function() == 74);
    printf("parent function call=%d\n", function());
    symbol(handle, "parent handle", leaf_symbol);
}

static int visibility(const char *scope, const char *query,
                      const char *parent, const char *leaf) {
    printf("=== visibility scope=%s query=%s ===\n", scope, query);
    observe("before_dlopen", parent, leaf);
    assert(!present(parent) && !present(leaf));
    void *explicit_leaf = NULL;
    if (!strncmp(scope, "prelocal", 8)) {
        explicit_leaf = open(leaf, RTLD_NOW | RTLD_LOCAL, "explicit local leaf");
        assert(explicit_leaf && present(leaf));
        assert(dlsym(explicit_leaf, leaf_symbol));
        observe("after_explicit_local_leaf", parent, leaf);
    }
    int global_parent = !strcmp(scope, "global") ||
                        !strcmp(scope, "prelocal-global");
    void *handle = open(parent, RTLD_NOW |
                        (global_parent ? RTLD_GLOBAL : RTLD_LOCAL), "parent");
    if (!handle)
        return 3;
    assert(present(parent) && present(leaf));
    check_parent(handle);
    observe("before_query", parent, leaf);
    if (strcmp(query, "none")) {
        uint32_t options = !strcmp(query, "loaded-only")
            ? NSADDIMAGE_OPTION_RETURN_ONLY_IF_LOADED : 0;
        const struct mach_header *before = present(leaf);
        const struct mach_header *result = NSAddImage(leaf, options);
        printf("NSAddImage path=%s options=%#x result=%p prior_leaf_header=%p same=%d\n",
               leaf, options, (const void *)result, (const void *)before,
               result != NULL && result == before);
    }
    observe("after_query", parent, leaf);
    close_handle(handle, "parent");
    observe("after_parent_close", parent, leaf);
    if (explicit_leaf) {
        close_handle(explicit_leaf, "explicit leaf");
        observe("after_explicit_leaf_close", parent, leaf);
    }
    return 0;
}

static int rpath(const char *preopen, const char *parent, const char *leaf) {
    printf("=== rpath preopen=%s DYLD_LIBRARY_PATH=%s ===\n",
           preopen, getenv("DYLD_LIBRARY_PATH") ?: "(unset)");
    assert(!present(parent) && !present(leaf));
    observe("initial", parent, leaf);
    void *leaf_handle = NULL;
    if (strcmp(preopen, "none")) {
        leaf_handle = open(leaf, RTLD_NOW |
                          (!strcmp(preopen, "global") ? RTLD_GLOBAL : RTLD_LOCAL),
                          "absolute leaf");
        if (!leaf_handle)
            return 3;
        assert(dlsym(leaf_handle, leaf_symbol));
    }
    observe("before_plugin", parent, leaf);
    void *parent_handle = open(parent, RTLD_NOW | RTLD_LOCAL, "rpath plugin");
    if (parent_handle)
        check_parent(parent_handle);
    observe("after_plugin", parent, leaf);
    close_handle(parent_handle, "plugin");
    observe("after_plugin_close", parent, leaf);
    close_handle(leaf_handle, "leaf");
    observe("after_leaf_close", parent, leaf);
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc == 6 && !strcmp(argv[1], "visibility"))
        return visibility(argv[2], argv[3], argv[4], argv[5]);
    if (argc == 5 && !strcmp(argv[1], "rpath"))
        return rpath(argv[2], argv[3], argv[4]);
    return 2;
}
