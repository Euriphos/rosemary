/* Export table for Linux cross-linking. */
void *dlopen(const char *p, int mode) { return 0; }
int dlclose(void *handle) { return 0; }
void *dlsym(void *handle, const char *name) { return 0; }
const char *dlerror(void) { return 0; }
unsigned _dyld_image_count(void) { return 0; }
const char *_dyld_get_image_name(unsigned i) { return 0; }
const void *_dyld_get_image_header(unsigned i) { return 0; }
void _dyld_register_func_for_add_image(void *callback) {}
void _dyld_register_func_for_remove_image(void *callback) {}
int printf(const char *format, ...) { return 0; }
int getpid(void) { return 0; }
long read(int fd, void *data, unsigned long size) { return 0; }
int fflush(void *stream) { return 0; }
void exit(int status) { __builtin_trap(); }
