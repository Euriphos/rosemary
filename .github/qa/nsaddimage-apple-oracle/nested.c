#include <assert.h>
#include <dlfcn.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>

static const struct mach_header *check(const char *path, const char *mangled, const void *address) {
    Dl_info info;
    assert(dladdr(address, &info) != 0);
    const struct mach_header *header = NSAddImage(path, NSADDIMAGE_OPTION_RETURN_ONLY_IF_LOADED);
    assert(header != NULL);
    assert((const void *)header == info.dli_fbase);
    assert(header->magic == MH_MAGIC_64);
    NSSymbol symbol = NSLookupSymbolInImage(header, mangled, NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR);
    assert(symbol != NULL);
    assert(NSAddressOfSymbol(symbol) == address);
    printf("nested image %s: %p = dladdr, NSLookupSymbolInImage addresses match\n", path, (const void *)header);
    return header;
}

int main(int argc, char **argv) {
    if (argc != 5) return 2;
    const char *root = argv[1], *middle = argv[2], *leaf = argv[3], *alias = argv[4];
    const uint32_t flags = NSADDIMAGE_OPTION_RETURN_ONLY_IF_LOADED;
    assert(NSAddImage(leaf, flags) == NULL);
    assert(NSAddImage(middle, flags) == NULL);
    void *handle = dlopen(root, RTLD_LAZY | RTLD_LOCAL);
    if (!handle) {
        fprintf(stderr, "%s\n", dlerror());
        return 3;
    }
    const void *leaf_symbol = dlsym(handle, "rosemary_nsaddimage_probe");
    const void *middle_symbol = dlsym(handle, "rosemary_companion_probe");
    assert(leaf_symbol != NULL && middle_symbol != NULL);
    assert(((int (*)(void))leaf_symbol)() == 73);
    assert(((int (*)(void))middle_symbol)() == 74);
    const struct mach_header *leaf_header = check(leaf, "_rosemary_nsaddimage_probe", leaf_symbol);
    const struct mach_header *middle_header = check(middle, "_rosemary_companion_probe", middle_symbol);
    assert(middle_header != leaf_header);
    const struct mach_header *alias_header = NSAddImage(alias, flags);
    printf("alias %s => %p (original %p)\n", alias, (const void *)alias_header, (const void *)leaf_header);
    if (alias_header != NULL) assert(alias_header == leaf_header);
    assert(dlclose(handle) == 0);
    printf("after root dlclose, NOLOAD leaf=%p middle=%p (informational lifetime reference)\n",
           (const void *)NSAddImage(leaf, flags), (const void *)NSAddImage(middle, flags));
    return 0;
}
