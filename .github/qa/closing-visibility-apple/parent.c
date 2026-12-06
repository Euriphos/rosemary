extern int rqa_closing_leaf_probe_947926(void);
static void (*observer)(void);

int rqa_closing_parent_probe_947926(void) {
    return rqa_closing_leaf_probe_947926() + 1;
}
void rqa_closing_set_observer_947926(void (*callback)(void)) {
    observer = callback;
}
__attribute__((destructor))
static void observe_close(void) {
    if (observer)
        observer();
}
