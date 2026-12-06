#include <assert.h>
#include <dlfcn.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    assert(argc == 5 || argc == 7);
    int global = strcmp(argv[4], "global") == 0;
    void *leaf = dlopen(argv[1], RTLD_NOW | (global ? RTLD_GLOBAL : RTLD_LOCAL));
    if (!leaf) { fprintf(stderr, "leaf: %s\n", dlerror()); return 11; }
    void *expected = dlsym(leaf, "external_value");
    assert(expected && ((int(*)(void))expected)() == 73);
    printf("%s RTLD_DEFAULT external_value=%s before root\n", argv[4], dlsym(RTLD_DEFAULT, "external_value") ? "visible" : "absent");
    void *root = dlopen(argv[2], RTLD_NOW | RTLD_LOCAL);
    if (!root) { fprintf(stderr, "root: %s\n", dlerror()); return 13; }
    const struct mach_header *header = NSAddImage(argv[3], NSADDIMAGE_OPTION_RETURN_ONLY_IF_LOADED);
    assert(header && header->magic == MH_MAGIC_64);
    if (argc == 7) {
        uint32_t options = (uint32_t)strtoul(argv[5], NULL, 0);
        printf("isolated %s options=%u symbol=%s about to lookup\n", argv[4], options, argv[6]);
        fflush(stdout);
        NSSymbol result = NSLookupSymbolInImage(header, argv[6], options);
        printf("isolated %s options=%u symbol=%s returned %p\n", argv[4], options, argv[6], (void *)result);
        return 0;
    }
    NSSymbol alias = NSLookupSymbolInImage(header, "_aliased_value", NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR);
    NSSymbol whole = NSLookupSymbolInImage(header, "_external_value", NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR);
    printf("%s NSLookupSymbolInImage alias=%p original=%p expected=%p\n", argv[4], alias ? NSAddressOfSymbol(alias) : NULL, whole ? NSAddressOfSymbol(whole) : NULL, expected);
    if (alias) assert(NSAddressOfSymbol(alias) == expected);
    if (whole) assert(NSAddressOfSymbol(whole) == expected);
    const struct mach_header *leaf_header = NSAddImage(argv[1], NSADDIMAGE_OPTION_RETURN_ONLY_IF_LOADED);
    assert(leaf_header && leaf_header != header);
    for (uint32_t mode = 0; mode < 4; mode++) {
        uint32_t options = mode | NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR;
        NSSymbol alias_result = NSLookupSymbolInImage(header, "_aliased_value", options);
        NSSymbol whole_result = NSLookupSymbolInImage(header, "_external_value", options);
        NSSymbol own_result = NSLookupSymbolInImage(leaf_header, "_external_value", options);
        NSSymbol missing_result = NSLookupSymbolInImage(header, "_root_value", options);
        printf("%s options=0x%x alias=%p whole=%p own=%p missing=%p\n", argv[4], options,
               (void*)alias_result, (void*)whole_result, (void*)own_result, (void*)missing_result);
        assert(alias_result == NULL && whole_result == NULL && missing_result == NULL);
        assert(own_result && NSAddressOfSymbol(own_result) == expected);
    }
    uint32_t count = _dyld_image_count();
    void *middle = dlopen(argv[3], RTLD_NOW | RTLD_LOCAL);
    assert(middle);
    const struct mach_header *again = NSAddImage(argv[3], NSADDIMAGE_OPTION_RETURN_ONLY_IF_LOADED);
    assert(again == header && _dyld_image_count() == count);
    void *dlsym_alias = dlsym(middle, "aliased_value");
    printf("%s direct carried dlopen: unchanged image count/header, alias=%p\n", argv[4], dlsym_alias);
    if (dlsym_alias) assert(dlsym_alias==expected);
    return 0;
}
