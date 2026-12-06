extern void holding_constructor(void);
__attribute__((constructor)) static void block_load(void) { holding_constructor(); }
