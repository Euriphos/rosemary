#ifdef PROBE_WITHOUT_SDK
__attribute__((objc_root_class))
@interface NSObject
- (signed char)respondsToSelector:(SEL)selector;
@end
@interface NSString : NSObject
+ (instancetype)stringWithUTF8String:(const char *)bytes;
- (const char *)UTF8String;
@end
@interface NSBundle : NSObject
+ (instancetype)bundleWithPath:(NSString *)path;
- (NSString *)pathForResource:(NSString *)name ofType:(NSString *)ext inDirectory:(NSString *)directory;
- (NSString *)pathForResource:(NSString *)name ofType:(NSString *)ext inDirectory:(NSString *)directory forLocalization:(NSString *)language;
@end
extern int printf(const char *, ...);
extern int fflush(void *);
extern int strcmp(const char *, const char *);
extern char *strstr(const char *, const char *);
#else
#import <Foundation/Foundation.h>
#include <stdio.h>
#include <string.h>
#endif

static NSString *string(const char *text) {
    return [NSString stringWithUTF8String:text];
}

static void record(const char *label, NSString *path) {
    const char *relative = "(nil)";
    if (path) {
        const char *absolute = [path UTF8String];
        const char *marker = absolute ? strstr(absolute, "/Contents/Resources/") : 0;
        relative = marker ? marker + sizeof("/Contents/Resources/") - 1
                          : (absolute ? absolute : "(conversion failed)");
    }
    printf("%s\t%s\n", label, relative);
    fflush(0);
}

int main(int argc, char **argv) {
    if (argc != 3) return 64;
    @autoreleasepool {
        NSBundle *bundle = [NSBundle bundleWithPath:string(argv[1])];
        if (!bundle) {
            printf("bundle\t(open failed)\n");
            return 65;
        }
        NSString *ext = string("txt");
        NSString *directory = string("Docs");
        if (strcmp(argv[2], "control") == 0) {
            NSString *found = [bundle pathForResource:string("shared") ofType:ext inDirectory:directory];
            record("three-argument control", found);
            return found ? 0 : 66;
        }
        if (strcmp(argv[2], "guarded") == 0) {
            int supported = [bundle respondsToSelector:@selector(pathForResource:ofType:inDirectory:forLocalization:)] != 0;
            printf("four-argument selector present\t%d\n", supported);
            fflush(0);
            if (!supported) return 3;
        } else if (strcmp(argv[2], "direct") != 0) {
            return 64;
        }
        const struct { const char *label, *name, *language; } cases[] = {
            {"explicit de", "title", "de"},
            {"only development-language file, request fr", "only-en", "fr"},
            {"global file, request fr", "shared", "fr"},
            {"global and localized both exist", "collision", "de"},
            {"missing file", "absent", "de"},
        };
        for (unsigned i = 0; i < sizeof(cases) / sizeof(cases[0]); ++i) {
            record(cases[i].label, [bundle pathForResource:string(cases[i].name)
                                                   ofType:ext inDirectory:directory
                                          forLocalization:string(cases[i].language)]);
        }
        return 0;
    }
}
