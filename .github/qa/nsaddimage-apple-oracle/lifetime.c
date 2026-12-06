#include <assert.h>
#include <dlfcn.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <limits.h>

static const struct mach_header *present(const char *path) {
    char target[PATH_MAX], candidate[PATH_MAX];
    assert(realpath(path, target));
    for (uint32_t i = 0; i < _dyld_image_count(); i++) {
        const char *name = _dyld_get_image_name(i);
        if (name && realpath(name, candidate) && !strcmp(candidate, target))
            return _dyld_get_image_header(i);
    }
    return NULL;
}

int main(int argc, char **argv) {
    if (argc != 5) return 2;
    const char *mode = argv[1], *root=argv[2], *middle=argv[3], *leaf=argv[4];
    assert(!present(root) && !present(middle) && !present(leaf));
    void *h = dlopen(root, RTLD_LAZY | RTLD_LOCAL);
    if (!h) { fprintf(stderr, "%s\n", dlerror()); return 3; }
    const struct mach_header *headers[3] = {present(root), present(middle), present(leaf)};
    for (int i=0; i<3; i++) assert(headers[i] != NULL);
    const char *queried = !strcmp(mode, "root") ? root : !strcmp(mode, "middle") ? middle : !strcmp(mode, "leaf") ? leaf : NULL;
    if (queried) {
        const struct mach_header *expected = present(queried);
        assert(NSAddImage(queried, NSADDIMAGE_OPTION_RETURN_ONLY_IF_LOADED) == expected);
    } else assert(!strcmp(mode, "none"));
    assert(dlclose(h) == 0);
    const struct mach_header *after[3] = {present(root), present(middle), present(leaf)};
    for (int i=0; i<3; i++) if (after[i]) assert(after[i] == headers[i]);
    printf("mode=%s after_dlclose root=%s middle=%s leaf=%s\n", mode,
           after[0] ? "loaded" : "unloaded", after[1] ? "loaded" : "unloaded", after[2] ? "loaded" : "unloaded");
    return 0;
}
