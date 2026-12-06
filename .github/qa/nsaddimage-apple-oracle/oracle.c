#include <assert.h>
#include <dlfcn.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>

#if LAUNCH_LINKED
extern int rosemary_nsaddimage_probe(void);
#endif

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    const char *path = argv[1];
    const uint32_t flags = NSADDIMAGE_OPTION_RETURN_ONLY_IF_LOADED;
    const struct mach_header *first = NSAddImage(path, flags);
#if LAUNCH_LINKED
    assert(rosemary_nsaddimage_probe() == 73);
    const void *symbol = (const void *)&rosemary_nsaddimage_probe;
    assert(first != NULL);
#else
    assert(first == NULL);
    puts("not loaded: NSAddImage returned NULL");
    void *handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!handle) {
        fprintf(stderr, "%s\n", dlerror());
        return 3;
    }
    const void *symbol = dlsym(handle, "rosemary_nsaddimage_probe");
    assert(symbol != NULL);
#endif
    Dl_info info;
    assert(dladdr(symbol, &info) != 0);
    const struct mach_header *header = NSAddImage(path, flags);
    assert(header != NULL);
    assert((const void *)header == info.dli_fbase);
    assert(header->magic == MH_MAGIC_64);
#if LAUNCH_LINKED
    assert(header == first);
    printf("launch loaded: %p == dladdr header %p\n", (const void *)header, info.dli_fbase);
#else
    printf("dynamically loaded: %p == dladdr header %p\n", (const void *)header, info.dli_fbase);
#endif
    return 0;
}
