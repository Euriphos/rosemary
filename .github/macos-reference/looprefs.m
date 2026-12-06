#import <Foundation/Foundation.h>
#include <CoreFoundation/CoreFoundation.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>

static CFTypeRef (*volatile take)(CFTypeRef)=CFRetain;
static CFTypeRef (*volatile deferRelease)(CFTypeRef)=CFAutorelease;
static CFIndex (*volatile count)(CFTypeRef)=CFGetRetainCount;
static void observation(CFTypeRef object) {
    CFIndex before=count(object), taken, queued;
    @autoreleasepool {
        CFTypeRef copy=take(object);
        taken=count(object);
        deferRelease(copy);
        queued=count(object);
    }
    CFIndex drained=count(object);
    printf("retained=%ld queued=%ld drained=%ld\n",(long)(taken-before),(long)(queued-before),(long)(drained-before));
    fprintf(stderr,"raw before=%ld retained=%ld queued=%ld drained=%ld\n",(long)before,(long)taken,(long)queued,(long)drained);
}
static void *run(void *arg) {
    @autoreleasepool {
        if(arg) [NSRunLoop currentRunLoop];
        observation(CFRunLoopGetCurrent());
    }
    return NULL;
}
int main(int argc,char **argv) {
    if(argc!=2)return 64;
    @autoreleasepool {
        if(!strcmp(argv[1],"worker") || !strcmp(argv[1],"worker-ns")) {
            pthread_t t;
            if(pthread_create(&t,NULL,run,!strcmp(argv[1],"worker-ns")?(void *)1:NULL) || pthread_join(t,NULL))return 5;
        }else if(!strcmp(argv[1],"main") || !strcmp(argv[1],"main-ns")) {
            run(!strcmp(argv[1],"main-ns")?(void *)1:NULL);
        }else if(!strcmp(argv[1],"main-get") || !strcmp(argv[1],"main-both") || !strcmp(argv[1],"main-prime")){
            if(strcmp(argv[1],"main-get")) [NSRunLoop mainRunLoop];
            if(strcmp(argv[1],"main-prime")) CFRunLoopGetMain();
            observation(CFRunLoopGetCurrent());
        }else if(!strcmp(argv[1],"data")){
            CFMutableDataRef d=CFDataCreateMutable(NULL,0);
            observation(d);
            CFRelease(d);
        }else return 64;
    }
    return 0;
}
