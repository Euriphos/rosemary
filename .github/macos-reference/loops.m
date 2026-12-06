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
static void timer(CFRunLoopTimerRef unused,void *context){ (void)unused;(void)context; }
static void *worker(void *unused) {
    (void)unused;
    @autoreleasepool {
        NSRunLoop *local=NSRunLoop.currentRunLoop;
        printf("own=%d stable=%d mainStable=%d mainCF=%d localCF=%d distinctCF=%d\n", local!=mainNS, local==NSRunLoop.currentRunLoop,
            NSRunLoop.mainRunLoop==mainNS,[NSRunLoop.mainRunLoop getCFRunLoop]==mainCF,[local getCFRunLoop]==CFRunLoopGetCurrent(), [local getCFRunLoop]!=mainCF);
        // Pumping another thread's NSRunLoop must not consume main-thread sources.
        BOOL peer=[mainNS runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
        printf("peer=%d\n",!!peer);
    }
    return NULL;
}
int main(int argc,char **argv) {
    if(argc!=2) return 64;
    @autoreleasepool {
        mainNS=NSRunLoop.mainRunLoop; mainCF=CFRunLoopGetMain();
        if(!strcmp(argv[1],"identity")) {
            printf("main current=%d cf=%d\n",mainNS==NSRunLoop.currentRunLoop,[mainNS getCFRunLoop]==mainCF);
            pthread_t t; if(pthread_create(&t,NULL,worker,NULL)) return 4;
            if(pthread_join(t,NULL)) return 5;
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
