#import <Foundation/Foundation.h>
#import <CoreFoundation/CoreFoundation.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>

static NSRunLoop *mainNS;
static CFRunLoopRef mainCF;
static char marks[32];
static unsigned count;
@interface Observer : NSObject
-(void)record:(NSString *)letter;
@end
@implementation Observer
-(void)record:(NSString *)letter { if(count+1<sizeof marks) marks[count++]=[letter UTF8String][0]; }
@end
static unsigned fires, insideValid;
@interface Reentrant : NSObject
-(void)fire:(NSTimer *)timer;
@end
@implementation Reentrant
-(void)fire:(NSTimer *)timer {
    if(timer.valid) insideValid++;
    if(++fires==1) [timer fire];
}
@end
static int timer_reentrant(BOOL scheduled,BOOL repeats) {
    Reentrant *target=[Reentrant new];
    NSTimer *t=[NSTimer timerWithTimeInterval:0.01 target:target selector:@selector(fire:) userInfo:nil repeats:repeats];
    if(!t) return 3;
    if(scheduled){
        [NSRunLoop.currentRunLoop addTimer:t forMode:NSDefaultRunLoopMode];
        [NSRunLoop.currentRunLoop runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.04]];
    }else [t fire];
    printf("fires=%u validInside=%u validAfter=%d\n",fires,insideValid,!!t.valid);
    [t invalidate]; return 0;
}
static NSRunLoop *exitingLoop;
static unsigned destroyed,gotLoop,sameLoop;
static CFRunLoopRef ownedCF;
@interface ProbeAtExit : NSObject
-(void)unused:(id)object;
@end
@implementation ProbeAtExit
-(void)unused:(id)object { (void)object; }
-(void)dealloc {
    NSRunLoop *other=[NSRunLoop currentRunLoop];
    destroyed++;gotLoop=(other!=nil);sameLoop=(other==exitingLoop);
    [super dealloc];
}
@end
static void *exitWorker(void *unused) {
    (void)unused;
    @autoreleasepool {
        exitingLoop=[NSRunLoop currentRunLoop];
        if(unused){ [exitingLoop retain]; ownedCF=(CFRunLoopRef)CFRetain([exitingLoop getCFRunLoop]); }
        ProbeAtExit *o=[ProbeAtExit new];
        [exitingLoop performSelector:@selector(unused:) target:o argument:nil order:0 modes:@[@"NeverPumpedMode"]];
        [o release];
    }
    return NULL;
}
static void *emptyMode(void *unused) {
    (void)unused;
    @autoreleasepool {
        NSRunLoop *l=NSRunLoop.currentRunLoop;
        Observer *o=[Observer new]; NSString *mode=@"PrivateProbeMode";
        BOOL empty=[l runMode:mode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
        [l performSelector:@selector(record:) target:o argument:@"q" order:1 modes:@[mode]];
        BOOL turn=[l runMode:mode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.04]];
        printf("empty=%d with-perform=%d marks=%s\n",!!empty,!!turn,marks);
    }
    return NULL;
}
static void timer(CFRunLoopTimerRef unused,void *context){ (void)unused;(void)context; }
static void *worker(void *unused) {
    BOOL exercise=unused!=NULL;
    @autoreleasepool {
        NSRunLoop *local=NSRunLoop.currentRunLoop;
        printf("own=%d stable=%d mainStable=%d mainCF=%d localCF=%d distinctCF=%d\n", local!=mainNS, local==NSRunLoop.currentRunLoop,
            NSRunLoop.mainRunLoop==mainNS,[NSRunLoop.mainRunLoop getCFRunLoop]==mainCF,[local getCFRunLoop]==CFRunLoopGetCurrent(), [local getCFRunLoop]!=mainCF);
        // Pumping another thread's NSRunLoop must not consume main-thread sources.
        BOOL peer=[mainNS runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
        printf("peer=%d\n",!!peer);
        if(exercise) {
            Observer *observer=(Observer *)unused;
            [local performSelector:@selector(record:) target:observer argument:@"w" order:1 modes:@[NSDefaultRunLoopMode]];
            CFRunLoopTimerRef source=CFRunLoopTimerCreate(NULL,CFAbsoluteTimeGetCurrent()+0.01,0,0,0,timer,NULL);
            CFRunLoopAddTimer(CFRunLoopGetCurrent(),source,kCFRunLoopDefaultMode);
            [local runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.03]];
            CFRunLoopTimerInvalidate(source); CFRelease(source);
        }
    }
    return NULL;
}
int main(int argc,char **argv) {
    if(argc!=2) return 64;
    @autoreleasepool {
        mainNS=NSRunLoop.mainRunLoop; mainCF=CFRunLoopGetMain();
        if(!strncmp(argv[1],"timer-",6)) return timer_reentrant(strstr(argv[1],"scheduled")!=NULL,strstr(argv[1],"repeat")!=NULL);
        if(!strcmp(argv[1],"cf-autorelease")){
            CFRunLoopRef loop=CFRunLoopGetCurrent();
            CFIndex base=CFGetRetainCount(loop);
            CFIndex retained,queued;
            @autoreleasepool {
                CFRetain(loop);
                retained=CFGetRetainCount(loop)-base;
                CFAutorelease(loop);
                queued=CFGetRetainCount(loop)-base;
            }
            printf("retained=%ld queued=%ld drained=%ld\n",(long)retained,(long)queued,(long)(CFGetRetainCount(loop)-base));
            return 0;
        }
        if(!strcmp(argv[1],"exit-retained")){
            pthread_t t; if(pthread_create(&t,NULL,exitWorker,(void *)1) || pthread_join(t,NULL))return 5;
            unsigned joined=destroyed;
            @autoreleasepool{[exitingLoop release];}
            unsigned afterNS=destroyed;
            @autoreleasepool{CFRelease(ownedCF);}
            printf("at-join=%u after-NS=%u after-CF=%u\n",joined,afterNS,destroyed);
            return 0;
        }
        if(!strcmp(argv[1],"exit-pending")) {
            pthread_t t; if(pthread_create(&t,NULL,exitWorker,NULL)) return 4;
            if(pthread_join(t,NULL)) return 5;
            printf("destroyed=%u loop=%u same=%u\n",destroyed,gotLoop,sameLoop);
            return 0;
        }
        if(!strcmp(argv[1],"empty-mode")) {
            pthread_t t; if(pthread_create(&t,NULL,emptyMode,NULL)) return 4;
            if(pthread_join(t,NULL)) return 5;
            return 0;
        }
        if(!strcmp(argv[1],"identity")) {
            printf("main current=%d cf=%d\n",mainNS==NSRunLoop.currentRunLoop,[mainNS getCFRunLoop]==mainCF);
            pthread_t t; if(pthread_create(&t,NULL,worker,NULL)) return 4;
            if(pthread_join(t,NULL)) return 5;
        } else if (!strcmp(argv[1],"thread-perform")) {
            Observer *observer=[Observer new]; NSArray *modes=@[NSDefaultRunLoopMode];
            if(![mainNS respondsToSelector:@selector(performSelector:target:argument:order:modes:)]) return 3;
            [mainNS performSelector:@selector(record:) target:observer argument:@"m" order:1 modes:modes];
            CFRunLoopTimerRef source=CFRunLoopTimerCreate(NULL,CFAbsoluteTimeGetCurrent()+0.2,0,0,0,timer,NULL);
            CFRunLoopAddTimer(mainCF,source,kCFRunLoopDefaultMode);
            pthread_t t; if(pthread_create(&t,NULL,worker,observer)) return 4;
            if(pthread_join(t,NULL)) return 5;
            printf("after worker=%s\n",marks);
            [mainNS runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
            printf("after main=%s\n",marks);
            CFRunLoopTimerInvalidate(source); CFRelease(source);
        } else {
            Observer *observer=[Observer new]; NSArray *modes=@[NSDefaultRunLoopMode];
            printf("schedule=%d cancel=%d cancelAll=%d\n",[mainNS respondsToSelector:@selector(performSelector:target:argument:order:modes:)],[mainNS respondsToSelector:@selector(cancelPerformSelector:target:argument:)],[mainNS respondsToSelector:@selector(cancelPerformSelectorsWithTarget:)]);
            if(![mainNS respondsToSelector:@selector(cancelPerformSelector:target:argument:)]) return 3;
            [mainNS performSelector:@selector(record:) target:observer argument:@"c" order:20 modes:modes];
            [mainNS performSelector:@selector(record:) target:observer argument:@"a" order:1 modes:modes];
            [mainNS performSelector:@selector(record:) target:observer argument:@"x" order:9 modes:modes];
            [mainNS cancelPerformSelector:@selector(record:) target:observer argument:@"x"];
            CFRunLoopTimerRef source=CFRunLoopTimerCreate(NULL,CFAbsoluteTimeGetCurrent()+0.02,0,0,0,timer,NULL);
            CFRunLoopAddTimer(mainCF,source,kCFRunLoopDefaultMode);
            [mainNS runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
            printf("delivered=%s\n",marks);
            CFRunLoopTimerInvalidate(source); CFRelease(source);
        }
        return 0;
    }
}
