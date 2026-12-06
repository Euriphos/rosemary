#import <AppKit/AppKit.h>
#include <stdio.h>
#include <string.h>

static NSWindow *probeWindow;
static NSView *expected;
static unsigned calls;
static unsigned long seen;
@interface KeyWindow : NSWindow @end
@implementation KeyWindow
-(void)_recalculateKeyViewLoopIfNeeded {}
-(BOOL)_keyViewLoopsMayCrossWindows {return NO;}
-(BOOL)makeFirstResponder:(NSResponder *)responder {
    if(responder==expected) {calls++; seen=(unsigned long)self.keyViewSelectionDirection; }
    return YES;
}
@end
@interface KeyView : NSView @end
@implementation KeyView
-(NSWindow *)window {return probeWindow;}
-(NSView *)nextValidKeyView {return expected;}
-(NSView *)previousValidKeyView {return expected;}
-(BOOL)acceptsFirstResponder {return YES;}
@end
@interface FocusView : NSView @end
@implementation FocusView
-(BOOL)acceptsFirstResponder {return YES;}
-(BOOL)needsPanelToBecomeKey {return YES;}
-(BOOL)becomeFirstResponder {printf("become direction=%lu\n",(unsigned long)self.window.keyViewSelectionDirection);return YES;}
-(BOOL)resignFirstResponder {printf("resign direction=%lu\n",(unsigned long)self.window.keyViewSelectionDirection);return YES;}
@end
static int responders(void) {
    [NSApplication sharedApplication];
    NSWindow *w=[[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,200,100) styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:YES];
    NSView *content=w.contentView;
    FocusView *a=[[FocusView alloc] initWithFrame:NSMakeRect(0,0,25,25)];
    FocusView *b=[[FocusView alloc] initWithFrame:NSMakeRect(30,0,25,25)];
    [content addSubview:a];[content addSubview:b];
    w.autorecalculatesKeyViewLoop=NO;
    a.nextKeyView=b;b.nextKeyView=a;
    printf("direct accept=%d\n",!![w makeFirstResponder:a]);
    [w selectKeyViewFollowingView:a];
    printf("forward active=%d after=%lu\n",w.firstResponder==b,(unsigned long)w.keyViewSelectionDirection);
    [w selectKeyViewPrecedingView:b];
    printf("back active=%d after=%lu\n",w.firstResponder==a,(unsigned long)w.keyViewSelectionDirection);
    return 0;
}
int main(int argc,char **argv) {
    @autoreleasepool {
        if(argc==2 && !strcmp(argv[1],"responders")) return responders();
        KeyWindow *w=[KeyWindow alloc];probeWindow=w;
        KeyView *start=[KeyView alloc];expected=[KeyView alloc];
        if(![w respondsToSelector:@selector(keyViewSelectionDirection)]){ puts("getter missing"); return 3; }
        printf("initial=%lu\n",(unsigned long)w.keyViewSelectionDirection);
        for(int i=0;i<2;i++){
            calls=0; seen=99;
            if(i)[w selectKeyViewPrecedingView:start]; else [w selectKeyViewFollowingView:start];
            printf("direction=%d selected=%u during=%lu after=%lu\n",i,calls,seen,(unsigned long)w.keyViewSelectionDirection);
        }
    }
    return 0;
}
