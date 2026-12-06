#ifndef VERSION
#error VERSION required
#endif
extern void reload_event(int version, int opening);
static int state = VERSION * 100;
__attribute__((constructor)) static void start(void) { reload_event(VERSION, 1); }
__attribute__((destructor)) static void stop(void) { reload_event(VERSION, 0); }
int reload_version(void) { return VERSION; }
int reload_step(void) { return ++state; }
const void *reload_data(void) { return &state; }
