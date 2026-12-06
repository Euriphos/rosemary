#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import <CoreFoundation/CoreFoundation.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>

static void frame(const char *label, CALayer *l) {
    CGRect r=l.frame;
    printf("%s super=%d frame=%.0f,%.0f,%.0f,%.0f\n",label,l.superlayer!=nil,r.origin.x,r.origin.y,r.size.width,r.size.height);
}
static void mask(void) {
    CALayer *parent=[CALayer layer], *mask=[CALayer layer], *orphan=[CALayer layer];
    parent.bounds=CGRectMake(0,0,100,100);
    mask.frame=CGRectMake(0,0,100,100);
    mask.autoresizingMask=kCALayerWidthSizable|kCALayerHeightSizable;
    parent.mask=mask;
    frame("attached",mask);
    parent.bounds=CGRectMake(0,0,130,170);
    frame("resized",mask);
    orphan.frame=CGRectMake(4,8,80,40);
    orphan.autoresizingMask=mask.autoresizingMask;
    [orphan resizeWithOldSuperlayerSize:CGSizeMake(100,100)];
    frame("detached",orphan);
}
static char which(NSView *v,NSView *const *items) {
    if(!v)return '-';
    for(int i=0;i<4;i++)if(v==items[i])return "ABCD"[i];
    return '?';
}
static void links(const char *label,NSView *const *items) {
    printf("%s",label);
    for(int i=0;i<4;i++)
        printf(" %c=%c/%c","ABCD"[i],which(items[i].previousKeyView,items),which(items[i].nextKeyView,items));
    puts("");
}
static void rewire(void) {
    NSView *v[4];
    for(int i=0;i<4;i++) v[i]=[[NSView alloc] initWithFrame:NSZeroRect];
    v[0].nextKeyView=v[1];links("AB",v);
    v[0].nextKeyView=v[2];links("AC",v);
    v[3].nextKeyView=v[2];links("DC",v);
    v[0].nextKeyView=nil;links("clearA",v);
    [v[3] release];v[3]=nil;links("releaseD",v);
}
static unsigned observed;
static void entry(CFRunLoopObserverRef observer,CFRunLoopActivity activity,void *context) {
    (void)observer;(void)context;
    if(activity==kCFRunLoopEntry)observed++;
}
static void tick(CFRunLoopTimerRef timer,void *context){(void)timer;(void)context;}
static void *observe_worker(void *arg) {
    @autoreleasepool {
        CFRunLoopRef loop=CFRunLoopGetCurrent();
        CFRunLoopObserverRef observer=CFRunLoopObserverCreate(NULL,kCFRunLoopEntry,true,0,entry,NULL);
        CFRunLoopAddObserver(loop,observer,kCFRunLoopDefaultMode);
        int alone=(int)CFRunLoopRunInMode(kCFRunLoopDefaultMode,.025,false);
        unsigned first=observed;
        CFRunLoopTimerRef timer=CFRunLoopTimerCreate(NULL,CFAbsoluteTimeGetCurrent()+10,0,0,0,tick,NULL);
        CFRunLoopAddTimer(loop,timer,kCFRunLoopDefaultMode);
        int timerMode=(int)CFRunLoopRunInMode(kCFRunLoopDefaultMode,.025,false);
        unsigned second=observed-first;
        CFRunLoopTimerInvalidate(timer);
        int drained=(int)CFRunLoopRunInMode(kCFRunLoopDefaultMode,.025,false);
        printf("alone=%d entered=%u timer=%d entered=%u drained=%d entered=%u\n",
               alone,first,timerMode,second,drained,observed-first-second);
        CFRunLoopObserverInvalidate(observer);CFRelease(timer);CFRelease(observer);
    }
    return arg;
}
static void *worker(void *opaque) {
    @autoreleasepool {
        int initial=(int)CFRunLoopRunInMode(kCFRunLoopDefaultMode,.035,false);
        [CATransaction setDisableActions:YES];
        int implicit=(int)CFRunLoopRunInMode(kCFRunLoopDefaultMode,.035,false);
        [CATransaction flush];
        int flushed=(int)CFRunLoopRunInMode(kCFRunLoopDefaultMode,.035,false);
        printf("before=%d implicit=%d flushed=%d\n",initial,implicit,flushed);
    }
    return opaque;
}
int main(int argc,char **argv) {
    if(argc!=2)return 64;
    @autoreleasepool {
        if(!strcmp(argv[1],"mask"))mask();
        else if(!strcmp(argv[1],"links"))rewire();
        else if(!strcmp(argv[1],"implicit-worker") || !strcmp(argv[1],"observer-worker")) {
            pthread_t t;
            if(pthread_create(&t,NULL,!strcmp(argv[1],"implicit-worker") ? worker : observe_worker,NULL) || pthread_join(t,NULL))return 1;
        }else return 64;
    }
    return 0;
}
