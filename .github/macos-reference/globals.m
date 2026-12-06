#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

extern const unsigned char ns_point[] __asm("_NSZeroPoint");
extern const unsigned char ns_rect[] __asm("_NSZeroRect");
extern const unsigned char ns_size[] __asm("_NSZeroSize");
extern const unsigned char ns_edge[] __asm("_NSEdgeInsetsZero");
extern const unsigned char cg_point[] __asm("_CGPointZero");
extern const unsigned char cg_rect[] __asm("_CGRectZero");
extern const unsigned char cg_size[] __asm("_CGSizeZero");

int main(void) {
    @autoreleasepool {
        void *ns=dlopen("/System/Library/Frameworks/Foundation.framework/Foundation",RTLD_LAZY);
        void *cg=dlopen("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics",RTLD_LAZY);
        void *cf=dlopen("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation",RTLD_LAZY);
        const struct {const char *name;const unsigned char *direct;size_t bytes;void *lib;} rows[]={
            {"NSZeroPoint",ns_point,sizeof(NSPoint),ns},{"NSZeroRect",ns_rect,sizeof(NSRect),ns},
            {"NSZeroSize",ns_size,sizeof(NSSize),ns},{"NSEdgeInsetsZero",ns_edge,sizeof(NSEdgeInsets),ns},
            {"CGPointZero",cg_point,sizeof(CGPoint),cg},{"CGRectZero",cg_rect,sizeof(CGRect),cg},{"CGSizeZero",cg_size,sizeof(CGSize),cg}
        };
        for(unsigned i=0;i<sizeof(rows)/sizeof(*rows);i++) {
            const unsigned char zero[32]={0};
            const void *flat=dlsym(RTLD_DEFAULT,rows[i].name), *owned=rows[i].lib?dlsym(rows[i].lib,rows[i].name):NULL;
            printf("%s bytes=%zu zero=%d import-flat=%d import-owner=%d\n",rows[i].name,rows[i].bytes,
                   !memcmp(rows[i].direct,zero,rows[i].bytes),rows[i].direct==flat,rows[i].direct==owned);
        }
        printf("cross-family distinct=%d,%d,%d\n", (const void *)ns_point!=(const void *)cg_point,
               (const void *)ns_rect!=(const void *)cg_rect,(const void *)ns_size!=(const void *)cg_size);
        void *first=dlopen("/System/Library/Frameworks/Foundation.framework/Foundation",RTLD_LAZY|RTLD_FIRST);
        void *urlns=dlsym(RTLD_DEFAULT,"NSURLTypeIdentifierKey");
        void *urlcf=dlsym(RTLD_DEFAULT,"kCFURLTypeIdentifierKey");
        printf("URL cells=%d objects=%d first-Foundation=%d\n",urlns&&urlns==urlcf,
               urlns&&urlcf&&*(void **)urlns==*(void **)urlcf,first&&dlsym(first,"NSURLTypeIdentifierKey")!=NULL);
        const char *names[]={"NSURLTypeIdentifierKey","kCFURLTypeIdentifierKey"};
        for(unsigned i=0;i<2;i++){
            const void *flat=dlsym(RTLD_DEFAULT,names[i]), *fc=cf?dlsym(cf,names[i]):NULL, *fn=ns?dlsym(ns,names[i]):NULL;
            printf("%s flat=%d CF=%d Foundation=%d flat-CF=%d flat-Foundation=%d\n",names[i],flat!=NULL,fc!=NULL,fn!=NULL,flat&&flat==fc,flat&&flat==fn);
        }
    }
    return 0;
}
