/* Compile one copy per library. Each function binds a real dependency. */
extern void fixture_event(unsigned slot, unsigned entering);
static int generation;

__attribute__((constructor))
static void start(void) {
    generation++;
    fixture_event(SLOT, 1);
}

__attribute__((destructor))
static void stop(void) {
    fixture_event(SLOT, 0);
}

#if SLOT == 0
extern int lifetime_middle(void);
extern int (*lifetime_middle_leaf_address(void))(void);
#ifndef LINEAR
extern int lifetime_side(void);
#endif
int lifetime_root(void) {
    return generation + lifetime_middle()
#ifndef LINEAR
         + lifetime_side()
#endif
        ;
}
int (*lifetime_root_leaf_address(void))(void) {
    return lifetime_middle_leaf_address();
}
#elif SLOT == 1
extern int lifetime_leaf(void);
int lifetime_middle(void) { return 10 * generation + lifetime_leaf(); }
int (*lifetime_middle_leaf_address(void))(void) { return lifetime_leaf; }
#elif SLOT == 2
extern int lifetime_leaf(void);
int lifetime_side(void) { return 20 * generation + lifetime_leaf(); }
#elif SLOT == 3
int lifetime_leaf(void) { return 100 * generation; }
#elif SLOT == 4
extern int lifetime_leaf(void);
int lifetime_other(void) { return 40 * generation + lifetime_leaf(); }
#else
#error unknown fixture node
#endif
