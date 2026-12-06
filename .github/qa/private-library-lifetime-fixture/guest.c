/* Keep the declarations SDK-independent so the exact source cross-builds. */
struct mach_header;
extern void *dlopen(const char *, int);
extern int dlclose(void *);
extern void *dlsym(void *, const char *);
extern const char *dlerror(void);
extern const struct mach_header *NSAddImage(const char *, unsigned);
extern void *NSLookupSymbolInImage(const struct mach_header *, const char *, unsigned);
extern void *NSAddressOfSymbol(void *);
extern unsigned _dyld_image_count(void);
extern const char *_dyld_get_image_name(unsigned);
extern const struct mach_header *_dyld_get_image_header(unsigned);
extern int printf(const char *, ...);
extern void exit(int);

enum { ROOT, MIDDLE, SIDE, LEAF, OTHER, COUNT };
enum { NOW_LOCAL = 2 | 4, ALREADY_LOADED = 4, LOOKUP_RETURN_ON_ERROR = 4 };

static const char *const files[COUNT] = {
    "lifetime-root.dylib", "lifetime-middle.dylib", "lifetime-side.dylib",
    "lifetime-leaf.dylib", "lifetime-other.dylib"
};
static const char *const paths[COUNT] = {
    "./lifetime-root.dylib", "./lifetime-middle.dylib", "./lifetime-side.dylib",
    "./lifetime-leaf.dylib", "./lifetime-other.dylib"
};
static const char *const aliases[COUNT] = {
    "./alias-root.dylib", "./alias-middle.dylib", "./alias-side.dylib",
    "./alias-leaf.dylib", "./alias-other.dylib"
};
static const char *const exports[COUNT] = {
    "_lifetime_root", "_lifetime_middle", "_lifetime_side",
    "_lifetime_leaf", "_lifetime_other"
};
static unsigned starts[COUNT], stops[COUNT];
static const struct mach_header *first[COUNT];

static void require(int condition, const char *check) {
    if (!condition) {
        printf("FAIL %s\n", check);
        exit(1);
    }
}

void fixture_event(unsigned slot, unsigned entering) {
    require(slot < COUNT, "event index");
    if (entering) starts[slot]++;
    else stops[slot]++;
}

static int equal(const char *left, const char *right) {
    while (*left && *left == *right) { left++; right++; }
    return *left == *right;
}

static const char *basename_of(const char *path) {
    const char *base = path;
    for (; *path; path++) if (*path == '/') base = path + 1;
    return base;
}

static const struct mach_header *listed(unsigned slot) {
    const struct mach_header *found = 0;
    const unsigned count = _dyld_image_count();
    for (unsigned i = 0; i < count; i++) {
        const char *path = _dyld_get_image_name(i);
        if (!path) continue;
        const char *base = basename_of(path);
        if (!equal(base, files[slot]) && !equal(base, basename_of(aliases[slot])))
            continue;
        require(found == 0, "a fixture image is listed once");
        found = _dyld_get_image_header(i);
        require(found != 0, "enumerated image has a header");
    }
    return found;
}

static void stage(const char *name, unsigned expected) {
    unsigned mask = 0;
    for (unsigned slot = 0; slot < COUNT; slot++) {
        const struct mach_header *header = listed(slot);
        if (header) {
            require(!first[slot] || header == first[slot], "mapped header remains identical");
            first[slot] = header;
            mask |= 1u << slot;
        }
    }
    printf("%s live=%02x starts=%u%u%u%u%u stops=%u%u%u%u%u\n", name, mask,
           starts[0], starts[1], starts[2], starts[3], starts[4],
           stops[0], stops[1], stops[2], stops[3], stops[4]);
    require(mask == expected, "live image mask");
    for (unsigned slot = 0; slot < COUNT; slot++) {
        require(starts[slot] == (first[slot] != 0), "initializes once per image");
        require(stops[slot] == ((first[slot] != 0) && !(mask & (1u << slot))),
                "finalizes once when removed");
    }
}

static void *open_image(const char *path) {
    void *handle = dlopen(path, NOW_LOCAL);
    if (!handle) {
        const char *error = dlerror();
        printf("dlopen %s %s\n", path, error ? error : "unknown");
    }
    require(handle != 0, "dlopen");
    return handle;
}

static void *symbol(const struct mach_header *header, unsigned slot) {
    void *result = NSLookupSymbolInImage(header, exports[slot], LOOKUP_RETURN_ON_ERROR);
    require(result != 0, "NSLookupSymbolInImage");
    return NSAddressOfSymbol(result);
}

static int call(void *address) {
    require(address != 0, "function address");
    return ((int (*)(void))address)();
}

int main(int argc, char **argv) {
    require(argc == 3, "usage: guest linear|diamond none|root|middle|leaf");
    const int diamond = equal(argv[1], "diamond");
    require(diamond || equal(argv[1], "linear"), "graph");
    int pin = -1;
    if (equal(argv[2], "root")) pin = ROOT;
    else if (equal(argv[2], "middle")) pin = MIDDLE;
    else if (equal(argv[2], "leaf")) pin = LEAF;
    else require(equal(argv[2], "none"), "mode");
    const unsigned leaf = 1u << LEAF;
    const unsigned graph = leaf | (1u << ROOT) | (1u << MIDDLE) |
        (diamond ? (1u << SIDE) : 0);
    const unsigned kept = pin == ROOT ? graph :
        pin == MIDDLE ? (1u << MIDDLE) | leaf : pin == LEAF ? leaf : 0;
    const int values[COUNT] = { diamond ? 231 : 111, 110, 120, 100, 140 };

    printf("graph=%s mode=%s\n", argv[1], argv[2]);
    stage("initial", 0);
    void *root = open_image(paths[ROOT]);
    stage("root-open", graph);
    require(call(dlsym(root, "lifetime_root")) == values[ROOT], "root dependency calls");

    void *other = 0;
    void *direct = 0;
    if (diamond) {
        other = open_image(paths[OTHER]);
        require(call(dlsym(other, "lifetime_other")) == values[OTHER], "shared leaf call");
        direct = open_image(aliases[LEAF]);
        void *direct_leaf = dlsym(direct, "lifetime_leaf");
        typedef int (*Leaf)(void);
        Leaf (*carried_leaf)(void) = (Leaf (*)(void))dlsym(root, "lifetime_root_leaf_address");
        require(carried_leaf != 0, "root exposes its carried leaf address");
        require(direct_leaf == (void *)carried_leaf(), "alias reuses the carried export");
        require(call(direct_leaf) == values[LEAF], "direct leaf call");
        stage("other-and-alias-open", graph | (1u << OTHER));
    }

    if (pin >= 0) {
        const struct mach_header *header = NSAddImage(paths[pin], ALREADY_LOADED);
        require(header == first[pin], "loaded query returns enumerated header");
        require(NSAddImage(aliases[pin], ALREADY_LOADED) == header, "alias returns same header");
        require(call(symbol(header, (unsigned)pin)) == values[pin], "queried image export");
        printf("query alias=same-header export=callable\n");
    }

    require(dlclose(root) == 0, "close root");
    stage("root-closed", kept | (diamond ? leaf | (1u << OTHER) : 0));
    if (diamond) {
        require(call(dlsym(other, "lifetime_other")) == values[OTHER], "other survives root close");
        require(dlclose(other) == 0, "close other");
        stage("other-closed", kept | leaf);
        require(call(dlsym(direct, "lifetime_leaf")) == values[LEAF], "direct survives both parents");
        require(dlclose(direct) == 0, "close independent alias handle");
        stage("alias-closed", kept);
    }
    if (pin >= 0)
        require(call(symbol(first[pin], (unsigned)pin)) == values[pin], "retained export after close");
    printf("PASS\n");
    return 0;
}
