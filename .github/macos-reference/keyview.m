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
int main(void) {
    @autoreleasepool {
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
