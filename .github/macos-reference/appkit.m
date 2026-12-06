#import <AppKit/AppKit.h>
#import <CoreServices/CoreServices.h>
#import <QuartzCore/QuartzCore.h>
#import <objc/message.h>
#import <objc/runtime.h>
#include <dlfcn.h>
#include <stdio.h>
#include <pthread.h>
#include <string.h>

@interface CATransaction (Probe)
+ (BOOL)addCommitHandler:(void (^)(void))block forPhase:(int)phase;
@end

static const char *text(NSString *value) { return value ? value.UTF8String : "(nil)"; }

static int colors(int dark) {
    NSAppearance *appearance = [NSAppearance appearanceNamed:dark ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua];
    if (appearance) [NSAppearance setCurrentAppearance:appearance];
    const char *names[] = {"alternateSelectedControlColor","controlAccentColor","controlBackgroundColor",
        "controlDarkShadowColor","controlHighlightColor","controlLightHighlightColor","controlShadowColor",
        "controlTextColor","disabledControlTextColor","headerColor","highlightColor","keyboardFocusIndicatorColor",
        "scrollBarColor","secondarySelectedControlColor","selectedMenuItemTextColor","selectedTextColor",
        "selectedTextBackgroundColor","shadowColor","textColor","windowBackgroundColor","windowFrameColor","windowFrameTextColor"};
    for (unsigned i=0;i<sizeof(names)/sizeof(names[0]);i++) {
        SEL sel=sel_registerName(names[i]);
        printf("%s ",names[i]);
        if (![NSColor respondsToSelector:sel]) { puts("missing"); continue; }
        NSColor *color=((id(*)(id,SEL))objc_msgSend)([NSColor class],sel);
        if (!color) { puts("nil"); continue; }
        long type = [color respondsToSelector:@selector(type)] ? color.type : -1;
        printf("class=%s type=%ld",object_getClassName(color),type);
        if (type==NSColorTypeCatalog) {
            printf(" labels=%s/%s",text(color.catalogNameComponent),text(color.colorNameComponent));
        }
        if ([color respondsToSelector:@selector(colorUsingColorSpace:)] && [NSColorSpace respondsToSelector:@selector(sRGBColorSpace)]) {
            NSColor *rgb=[color colorUsingColorSpace:NSColorSpace.sRGBColorSpace];
            if (rgb) {
                CGFloat r=0,g=0,b=0,a=0;
                [rgb getRed:&r green:&g blue:&b alpha:&a];
                printf(" rgba=%.6f,%.6f,%.6f,%.6f",(double)r,(double)g,(double)b,(double)a);
            } else printf(" rgba=(nil)");
        }
        putchar('\n'); fflush(stdout);
    }
    return 0;
}

static NSString *symbol_string(void *lib,const char *name) {
    if (!lib) return nil;
    NSString **slot=(NSString **)dlsym(lib,name);
    return slot ? *slot : nil;
}

static int workspace(void) {
    void *lib=dlopen("/System/Library/Frameworks/AppKit.framework/AppKit",RTLD_LAZY);
    for (NSString *name in @[@"NSWorkspaceWillPowerOffNotification",@"NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification"]) {
        NSString *s=symbol_string(lib,name.UTF8String);
        NSString *g=symbol_string(RTLD_DEFAULT,name.UTF8String);
        printf("%s=%s same=%d\n",name.UTF8String,text(s),s && s==g);
    }
    return 0;
}

static int uti(void) {
    void *lib=dlopen("/System/Library/Frameworks/CoreServices.framework/CoreServices",RTLD_LAZY);
    NSString *tag=symbol_string(lib,"kUTTagClassNSPboardType");
    NSString *g=symbol_string(RTLD_DEFAULT,"kUTTagClassNSPboardType");
    printf("tag=%s same=%d\n",text(tag),tag && tag==g);
    if (!tag) return 3;
    for (NSString *v in @[@"WebURLsWithTitlesPboardType",@"NSStringPboardType",@"NSFilenamesPboardType",@"public.utf8-plain-text"]) {
        CFStringRef id=UTTypeCreatePreferredIdentifierForTag((CFStringRef)tag,(CFStringRef)v,NULL);
        CFStringRef back=id ? UTTypeCopyPreferredTagWithClass(id,(CFStringRef)tag) : NULL;
        printf("%s type=%s tag=%s\n",text(v),text((NSString *)id),text((NSString *)back));
        if (back) CFRelease(back);
        if (id) CFRelease(id);
    }
    for (NSArray *v in @[
        @[@"WebURLsWithTitlesPboardType", @"public.data"], @[@"WebURLsWithTitlesPboardType",@"PUBLIC.DATA"],
        @[@"NSStringPboardType",@"public.data"], @[@"custom:tag,é",@"public.data"],
        @[@"USwAmple",@""], @[@"uswample",@""], @[@"",@"public.data"]]) {
        NSString *v0=[v objectAtIndex:0], *v1=[v objectAtIndex:1];
        CFStringRef id=UTTypeCreatePreferredIdentifierForTag((CFStringRef)tag,(CFStringRef)v0,
            v1.length ? (CFStringRef)v1 : NULL);
        printf("parented class=%s tag=%s parent=%s result=%s\n",text(tag),text(v0),text(v1),text((NSString *)id));
        if (id) CFRelease(id);
    }
    for (NSString *parent in @[@"",@"public.data",@"public.text",@"com.apple.package"]) {
        CFStringRef id=UTTypeCreatePreferredIdentifierForTag((CFStringRef)tag,CFSTR("WebURLsWithTitlesPboardType"),
            parent.length ? (CFStringRef)parent : NULL);
        NSString *idString=(NSString *)id;
        printf("conformance parent=%s id=%s data=%d item=%d text=%d self=%d upper=%d\n",text(parent),text(idString),
            !!UTTypeConformsTo(id,CFSTR("public.data")),!!UTTypeConformsTo(id,CFSTR("public.item")),
            !!UTTypeConformsTo(id,CFSTR("public.text")),!!UTTypeConformsTo(id,id),!!UTTypeConformsTo(id,CFSTR("PUBLIC.DATA")));
        if(id) CFRelease(id);
    }
    for (NSString *t in @[@"WebURLsWithTitlesPboardType",@"",@"Apple PDF pasteboard type",@"NSPDFPboardType",@"Apple URL pasteboard type",@"NSURLPboardType"]) {
        CFStringRef id=UTTypeCreatePreferredIdentifierForTag((CFStringRef)tag,(CFStringRef)t,CFSTR("public.data"));
        CFStringRef rev=UTTypeCopyPreferredTagWithClass(id,(CFStringRef)tag);
        CFStringRef casecls=UTTypeCopyPreferredTagWithClass(id,CFSTR("COM.APPLE.NSPBOARD-TYPE"));
        CFStringRef caseid=UTTypeCopyPreferredTagWithClass((CFStringRef)[(NSString *)id uppercaseString],(CFStringRef)tag);
        printf("copy tag=%s id=%s rev=%s upperclass=%s upperid=%s\n",text(t),text((NSString *)id),text((NSString *)rev),text((NSString *)casecls),text((NSString *)caseid));
        if(rev) CFRelease(rev); if(casecls) CFRelease(casecls); if(caseid) CFRelease(caseid); if(id) CFRelease(id);
    }
    CFStringRef other=UTTypeCreatePreferredIdentifierForTag(CFSTR("COM.APPLE.NSPBOARD-TYPE"),
        CFSTR("WebURLsWithTitlesPboardType"),CFSTR("public.data"));
    printf("uppercase class=%s\n",text((NSString *)other));
    if (other) CFRelease(other);
    return 0;
}

static char trace[200];
static unsigned used;
static void mark(char v) { if (used+1<sizeof(trace)) { trace[used++]=v; trace[used]='\0'; } }
static void clear(void) { used=0; trace[0]='\0'; }
static void report(const char *point) { printf("%s trace=%s\n",point,trace); fflush(stdout); }
static void add(char marker,int phase) {
    @try {
        BOOL result=[CATransaction addCommitHandler:^{mark(marker);} forPhase:phase];
        printf("add %c phase=%d accepted=%d\n",marker,phase,!!result);
    } @catch(NSException *exception) { printf("add %c phase=%d exception=%s\n",marker,phase,text(exception.name)); }
}
static void tick(CFRunLoopTimerRef timer,void *unused) { (void)timer;(void)unused; }
static void runloop(void) {
    CFRunLoopTimerRef timer=CFRunLoopTimerCreate(NULL,CFAbsoluteTimeGetCurrent()+0.02,0,0,0,tick,NULL);
    CFRunLoopAddTimer(CFRunLoopGetCurrent(),timer,kCFRunLoopDefaultMode);
    CFRunLoopRunInMode(kCFRunLoopDefaultMode,0.06,false);
    CFRunLoopTimerInvalidate(timer);
    CFRelease(timer);
}
static void *completionWorker(void *unused) {
    (void)unused;
    @autoreleasepool {
        [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark([NSThread isMainThread]?'M':'W'); }];
        [CATransaction commit];
        runloop();
    }
    return NULL;
}
static int transaction(const char *mode) {
    if (![CATransaction respondsToSelector:@selector(addCommitHandler:forPhase:)]) { puts("missing addCommitHandler:forPhase:"); return 3; }
    clear();
    if (!strcmp(mode,"phase5-values")) {
        BOOL getter=[CATransaction respondsToSelector:@selector(completionBlock)];
        printf("getter=%d\n",!!getter);
        [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark('A'); }];
        [CATransaction addCommitHandler:^{
            printf("before value=%d disabled=%d\n", getter && [CATransaction completionBlock]!=nil,!![CATransaction disableActions]);
            [CATransaction setCompletionBlock:^{ mark('B'); }];[CATransaction setDisableActions:YES];
            printf("after value=%d disabled=%d\n", getter && [CATransaction completionBlock]!=nil,!![CATransaction disableActions]);mark('H');
        } forPhase:5];
        [CATransaction commit];runloop(); report("first tick");
        [CATransaction begin]; [CATransaction commit]; [CATransaction flush]; runloop(); report("another tick");
    } else if (!strcmp(mode,"getter") || !strcmp(mode,"set-twice") || !strcmp(mode,"set-nil")) {
        BOOL getter=[CATransaction respondsToSelector:@selector(completionBlock)];
        printf("getter=%d\n",!!getter);
        [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark('A'); }];
        if (!strcmp(mode,"phase5-values")) {
        BOOL getter=[CATransaction respondsToSelector:@selector(completionBlock)];
        printf("getter=%d\n",!!getter);
        [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark('A'); }];
        [CATransaction addCommitHandler:^{
            printf("before value=%d disabled=%d\n", getter && [CATransaction completionBlock]!=nil,!![CATransaction disableActions]);
            [CATransaction setCompletionBlock:^{ mark('B'); }];[CATransaction setDisableActions:YES];
            printf("after value=%d disabled=%d\n", getter && [CATransaction completionBlock]!=nil,!![CATransaction disableActions]);mark('H');
        } forPhase:5];
        [CATransaction commit];runloop(); report("first tick");
        [CATransaction begin]; [CATransaction commit]; [CATransaction flush]; runloop(); report("another tick");
    } else if (!strcmp(mode,"getter")) {
            printf("outer getter=%d\n",getter && [CATransaction completionBlock]!=nil);
            [CATransaction begin];printf("nested inherits=%d\n", getter && [CATransaction completionBlock]!=nil);
            [CATransaction setCompletionBlock:nil];printf("nested after nil=%d\n",getter && [CATransaction completionBlock]!=nil);
            [CATransaction commit];
        } else if(!strcmp(mode,"set-twice")) [CATransaction setCompletionBlock:^{ mark('B'); }];
        else [CATransaction setCompletionBlock:nil];
        runloop(); report("before commit");
        [CATransaction commit];runloop();report("after commit");
    } else if(!strcmp(mode,"inner-drain")) {
        [CATransaction begin]; add('H',1); [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark('I'); }]; [CATransaction commit];runloop();report("inner tick");
        [CATransaction commit];runloop();report("outer tick");
    } else if(!strcmp(mode,"setter-in-phase1") || !strcmp(mode,"setter-in-phase5")) {
        int ph=strstr(mode,"phase5") ? 5 : 1;
        [CATransaction begin]; [CATransaction setCompletionBlock:^{ mark('A'); }];
        [CATransaction addCommitHandler:^{ mark('H'); [CATransaction setCompletionBlock:^{ mark('B'); }]; [CATransaction setDisableActions:YES]; } forPhase:ph];
        [CATransaction commit]; report("commit");
        printf("disabled=%d\n",!![CATransaction disableActions]); runloop();report("tick");
    } else if (!strcmp(mode,"worker-completion")) {
        pthread_t thread; if (pthread_create(&thread,NULL,completionWorker,NULL)) return 4;
        if(pthread_join(thread,NULL)) return 5;
        report("worker done"); runloop(); report("main tick");
    } else if (!strcmp(mode,"pending") || !strcmp(mode,"accepted-past") || !strcmp(mode,"rejected-past")) {
        if (!strcmp(mode,"phase5-values")) {
        BOOL getter=[CATransaction respondsToSelector:@selector(completionBlock)];
        printf("getter=%d\n",!!getter);
        [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark('A'); }];
        [CATransaction addCommitHandler:^{
            printf("before value=%d disabled=%d\n", getter && [CATransaction completionBlock]!=nil,!![CATransaction disableActions]);
            [CATransaction setCompletionBlock:^{ mark('B'); }];[CATransaction setDisableActions:YES];
            printf("after value=%d disabled=%d\n", getter && [CATransaction completionBlock]!=nil,!![CATransaction disableActions]);mark('H');
        } forPhase:5];
        [CATransaction commit];runloop(); report("first tick");
        [CATransaction begin]; [CATransaction commit]; [CATransaction flush]; runloop(); report("another tick");
    } else if (!strcmp(mode,"getter") || !strcmp(mode,"set-twice") || !strcmp(mode,"set-nil")) {
        BOOL getter=[CATransaction respondsToSelector:@selector(completionBlock)];
        printf("getter=%d\n",!!getter);
        [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark('A'); }];
        if (!strcmp(mode,"phase5-values")) {
        BOOL getter=[CATransaction respondsToSelector:@selector(completionBlock)];
        printf("getter=%d\n",!!getter);
        [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark('A'); }];
        [CATransaction addCommitHandler:^{
            printf("before value=%d disabled=%d\n", getter && [CATransaction completionBlock]!=nil,!![CATransaction disableActions]);
            [CATransaction setCompletionBlock:^{ mark('B'); }];[CATransaction setDisableActions:YES];
            printf("after value=%d disabled=%d\n", getter && [CATransaction completionBlock]!=nil,!![CATransaction disableActions]);mark('H');
        } forPhase:5];
        [CATransaction commit];runloop(); report("first tick");
        [CATransaction begin]; [CATransaction commit]; [CATransaction flush]; runloop(); report("another tick");
    } else if (!strcmp(mode,"getter")) {
            printf("outer getter=%d\n",getter && [CATransaction completionBlock]!=nil);
            [CATransaction begin];printf("nested inherits=%d\n", getter && [CATransaction completionBlock]!=nil);
            [CATransaction setCompletionBlock:nil];printf("nested after nil=%d\n",getter && [CATransaction completionBlock]!=nil);
            [CATransaction commit];
        } else if(!strcmp(mode,"set-twice")) [CATransaction setCompletionBlock:^{ mark('B'); }];
        else [CATransaction setCompletionBlock:nil];
        runloop(); report("before commit");
        [CATransaction commit];runloop();report("after commit");
    } else if(!strcmp(mode,"inner-drain")) {
        [CATransaction begin]; add('H',1); [CATransaction begin];
        [CATransaction setCompletionBlock:^{ mark('I'); }]; [CATransaction commit];runloop();report("inner tick");
        [CATransaction commit];runloop();report("outer tick");
    } else if(!strcmp(mode,"setter-in-phase1") || !strcmp(mode,"setter-in-phase5")) {
        int ph=strstr(mode,"phase5") ? 5 : 1;
        [CATransaction begin]; [CATransaction setCompletionBlock:^{ mark('A'); }];
        [CATransaction addCommitHandler:^{ mark('H'); [CATransaction setCompletionBlock:^{ mark('B'); }]; [CATransaction setDisableActions:YES]; } forPhase:ph];
        [CATransaction commit]; report("commit");
        printf("disabled=%d\n",!![CATransaction disableActions]); runloop();report("tick");
    } else if (!strcmp(mode,"worker-completion")) {
        pthread_t thread; if (pthread_create(&thread,NULL,completionWorker,NULL)) return 4;
        if(pthread_join(thread,NULL)) return 5;
        report("worker done"); runloop(); report("main tick");
    } else if (!strcmp(mode,"pending")) {
            add('x',1); [CATransaction flush]; runloop();
        } else {
            int ph=!strcmp(mode,"accepted-past")?2:1;
            [CATransaction begin];
            [CATransaction addCommitHandler:^{ mark('A');add('p',0); } forPhase:ph];
            [CATransaction commit]; [CATransaction flush]; runloop();
        }
        report("before explicit");
        [CATransaction begin]; add('b',1); [CATransaction commit]; report("explicit");
        runloop(); report("end");
    } else if (!strcmp(mode,"nested-completion")) {
        [CATransaction begin]; [CATransaction setCompletionBlock:^{ mark('O'); }];
        [CATransaction begin]; [CATransaction setCompletionBlock:^{ mark('I'); }];
        [CATransaction commit]; report("inner"); [CATransaction commit]; report("outer");
        runloop(); report("runloop");
    } else if (!strcmp(mode,"nested")) {
        [CATransaction begin];
        add('a',1);
        [CATransaction begin]; add('b',1); add('c',2); [CATransaction commit];
        report("inner commit");
        [CATransaction commit]; report("outer commit");
        [CATransaction flush]; report("flush");
    } else if (!strcmp(mode,"order")) {
        [CATransaction begin];
        for (int i=0;i<6;i++) add((char)('0'+i),i);
        add('A',1);
        [CATransaction setCompletionBlock:^{mark('C');}];
        [CATransaction commit]; report("commit");
        [CATransaction flush]; report("flush");
        runloop(); report("runloop");
    } else if (!strcmp(mode,"reentrant1") || !strcmp(mode,"reentrant2")) {
        int phase=!strcmp(mode,"reentrant1") ? 1:2;
        [CATransaction begin];
        BOOL installed=[CATransaction addCommitHandler:^{
            mark('X'); add('p',0); add('s',phase); add('n',phase==1 ? 2:5);
        } forPhase:phase];
        printf("outer installed=%d\n",!!installed);
        [CATransaction commit]; report("commit");
        [CATransaction flush]; report("first flush");
        runloop(); report("runloop"); [CATransaction flush]; report("second flush");
    } else {
        if (strstr(mode,"setting")) [CATransaction setDisableActions:YES];
        add('a',1); report("added");
        if (strstr(mode,"commit")) {
            @try { [CATransaction commit]; } @catch(NSException *e) { printf("commit exception=%s\n",text(e.name)); }
        } else if (strstr(mode,"flush")) [CATransaction flush];
        else runloop();
        report("after");
    }
    return 0;
}

int main(int argc,char **argv) {
    if (argc!=2) return 64;
    @autoreleasepool {
        if (!strncmp(argv[1],"colors-",7)) return colors(!strcmp(argv[1],"colors-dark"));
        if (!strcmp(argv[1],"workspace")) return workspace();
        if (!strcmp(argv[1],"uti")) return uti();
        return transaction(argv[1]);
    }
}
