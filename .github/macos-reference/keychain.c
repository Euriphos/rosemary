#include <Security/Security.h>
#include <CoreFoundation/CoreFoundation.h>
#include <pthread.h>
#include <stdio.h>
#include <stdint.h>

static OSStatus notice(SecKeychainEvent event, SecKeychainCallbackInfo *info, void *context) {
    (void)event;
    (void)info;
    (void)context;
    return 0;
}

static void *registered_after_exit(void *unused) {
    (void)unused;
    CFRunLoopGetCurrent();
    return (void *)(intptr_t)SecKeychainAddCallback(notice, 0x1800, NULL);
}

static void *remove_on_worker(void *unused) {
    (void)unused;
    return (void *)(intptr_t)SecKeychainRemoveCallback(notice);
}

static int invoke_worker(void *(*routine)(void *), const char *label) {
    pthread_t thread;
    void *result;
    if (pthread_create(&thread, NULL, routine, NULL) || pthread_join(thread, &result)) return 1;
    printf("%s=%ld\n", label, (long)(intptr_t)result);
    return 0;
}

int main(void) {
    CFRunLoopRef loop = CFRunLoopGetCurrent();
    printf("null-add=%d\n", (int)SecKeychainAddCallback(NULL, 0, NULL));
    printf("null-remove=%d\n", (int)SecKeychainRemoveCallback(NULL));
    printf("absent=%d\n", (int)SecKeychainRemoveCallback(notice));
    CFIndex before = CFGetRetainCount(loop);
    OSStatus registered = SecKeychainAddCallback(notice, 0, NULL);
    printf("zero-mask=%d retains=%ld\n", (int)registered, (long)(CFGetRetainCount(loop) - before));
    printf("duplicate=%d\n", (int)SecKeychainAddCallback(notice, 0x1800, (void *)1));
    if (invoke_worker(remove_on_worker, "other-thread-remove")) return 1;
    printf("balanced=%d\n", CFGetRetainCount(loop) == before);
    if (invoke_worker(registered_after_exit, "worker-add")) return 1;
    printf("after-exit-remove=%d\n", (int)SecKeychainRemoveCallback(notice));
    return 0;
}
