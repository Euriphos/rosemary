extern int rosemary_nsaddimage_probe(void);
int rosemary_companion_probe(void) { return rosemary_nsaddimage_probe() + 1; }
