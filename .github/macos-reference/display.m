#import <AppKit/AppKit.h>
#import <CoreFoundation/CoreFoundation.h>
#import <QuartzCore/QuartzCore.h>
#import <SystemConfiguration/SystemConfiguration.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

static int force(void) {
    typedef unsigned char (*Query)(void);
    Query gray=(Query)dlsym(RTLD_DEFAULT,"CGDisplayUsesForceToGray");
    printf("gray query=%d\n",!!gray);
    if(!gray) return 3;
    CFStringRef app=CFSTR("com.apple.CoreGraphics"),key=CFSTR("DisplayUseForcedGray");
    CFPropertyListRef before=CFPreferencesCopyValue(key,app,kCFPreferencesCurrentUser,kCFPreferencesAnyHost);
    int integer=1;
    CFNumberRef one=CFNumberCreate(NULL,kCFNumberIntType,&integer);
    const CFTypeRef values[]={NULL,kCFBooleanTrue,kCFBooleanFalse,CFSTR("true"),one};
    for(int i=0;i<5;i++){
        CFPreferencesSetValue(key,values[i],app,kCFPreferencesCurrentUser,kCFPreferencesAnyHost);
        CFPreferencesSynchronize(app,kCFPreferencesCurrentUser,kCFPreferencesAnyHost);
        printf("preference %d -> %d\n",i,!!gray());
    }
    CFPreferencesSetValue(key,before,app,kCFPreferencesCurrentUser,kCFPreferencesAnyHost);
    CFPreferencesSynchronize(app,kCFPreferencesCurrentUser,kCFPreferencesAnyHost);
    if(before) CFRelease(before); CFRelease(one);
    return 0;
}
static void notifications(void) {
    for(NSString *name in @[@"NSScreenColorSpaceDidChangeNotification",@"NSWorkspaceSessionDidBecomeActiveNotification",@"NSWorkspaceSessionDidResignActiveNotification"]) {
        void *lib=dlopen("/System/Library/Frameworks/AppKit.framework/AppKit",RTLD_LAZY);
        NSString **slot=lib?dlsym(lib,name.UTF8String):NULL;
        NSString **second=dlsym(RTLD_DEFAULT,name.UTF8String);
        printf("symbol=%s value=%s stable=%d\n",name.UTF8String,slot && *slot ? [(NSString *)*slot UTF8String]:"(nil)",slot && second && (*slot==*second));
    }
}
static int proxy(void) {
    void *lib=dlopen("/System/Library/Frameworks/SystemConfiguration.framework/SystemConfiguration",RTLD_LAZY);
    CFDictionaryRef prefs=SCDynamicStoreCopyProxies(NULL);
    printf("dictionary=%d\n",prefs && CFGetTypeID(prefs)==CFDictionaryGetTypeID());
    for(NSString *name in @[@"kSCPropNetProxiesProxyAutoDiscoveryEnable",@"kSCPropNetProxiesExcludeSimpleHostnames"]) {
        NSString **slot=lib?dlsym(lib,name.UTF8String):NULL;
        NSString **flat=dlsym(RTLD_DEFAULT,name.UTF8String);
        printf("key=%s value=%s stable=%d\n",name.UTF8String,slot && *slot ? (*slot).UTF8String:"(nil)",slot && flat && *slot==*flat);
        if(slot && *slot && prefs) (void)CFDictionaryGetValue(prefs,*slot);
    }
    if(prefs) CFRelease(prefs);
    return 0;
}
static int layers(void) {
    [CATransaction begin]; [CATransaction setDisableActions:YES];
    CALayer *p=[CALayer layer], *c=[CALayer layer], *g=[CALayer layer];
    printf("masks getter=%d setter=%d\n",[c respondsToSelector:@selector(autoresizingMask)],[c respondsToSelector:@selector(setAutoresizingMask:)]);
    if(![c respondsToSelector:@selector(setAutoresizingMask:)]) return 3;
    p.bounds=CGRectMake(0,0,100,100);c.frame=CGRectMake(10,20,30,40);g.frame=CGRectMake(1,1,5,6);
    [p addSublayer:c];[c addSublayer:g]; c.autoresizingMask=(CAAutoresizingMask)0x1b;g.autoresizingMask=(CAAutoresizingMask)0x12;
    p.bounds=CGRectMake(0,0,130,170);
    for(CALayer *l in @[c,g]){
        CGRect f=l.frame;printf("mask=%u frame=%.3f,%.3f,%.3f,%.3f\n",(unsigned)l.autoresizingMask,f.origin.x,f.origin.y,f.size.width,f.size.height);
    }
    c.autoresizingMask=(CAAutoresizingMask)0x80000000u;
    printf("high=%x\n",(unsigned)c.autoresizingMask);
    [CATransaction commit];
    return 0;
}
static NSInteger comparisons;
static NSComparisonResult byX(NSView *a,NSView *b,void *context) {
    if(context!=&comparisons) return NSOrderedSame;
    comparisons++;
    CGFloat x=a.frame.origin.x,y=b.frame.origin.x;
    return x<y ? (NSComparisonResult)(-(long long)(1LL<<40)) : x>y ? (NSComparisonResult)(1LL<<40) : NSOrderedSame;
}
static int views(void){
    NSView *root=[[NSView alloc] initWithFrame:NSMakeRect(0,0,10,10)];
    for(NSNumber *n in @[@2,@0,@1]) [root addSubview:[[NSView alloc]initWithFrame:NSMakeRect(n.doubleValue,0,1,1)]];
    printf("sort=%d\n",[root respondsToSelector:@selector(sortSubviewsUsingFunction:context:)]);
    if(![root respondsToSelector:@selector(sortSubviewsUsingFunction:context:)]) return 3;
    [root sortSubviewsUsingFunction:byX context:&comparisons];
    printf("called=%d sorted=",comparisons!=0);
    for (NSView *v in root.subviews) printf("%.0f",v.frame.origin.x);
    puts(""); return 0;
}
int main(int argc,char **argv){
    if(argc!=2)return 64;
    @autoreleasepool {
        if(!strcmp(argv[1],"gray"))return force();
        if(!strcmp(argv[1],"proxy"))return proxy();
        if(!strcmp(argv[1],"layer"))return layers();
        if(!strcmp(argv[1],"views"))return views();
        notifications(); return 0;
    }
}
