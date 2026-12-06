extern int rosemary_companion_probe(void);
int rosemary_consumer_probe(void) { return rosemary_companion_probe() + 1; }
