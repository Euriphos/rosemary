#import <Foundation/Foundation.h>
#include <stdio.h>
#include <string.h>

static NSString *s(const char *p) { return p ? [NSString stringWithUTF8String:p] : nil; }
static const char *relative(NSString *path) {
    if (!path) return "(nil)";
    const char *bytes = [path UTF8String];
    const char *mark = strstr(bytes, "/Contents/Resources/");
    return mark ? mark + sizeof("/Contents/Resources/") - 1 : bytes;
}

int main(int argc, char **argv) {
    if (argc != 2) return 64;
    @autoreleasepool {
        NSBundle *bundle = [NSBundle bundleWithPath:s(argv[1])];
        if (!bundle) return 65;
        const struct {const char *id,*name,*ext,*dir,*loc;} cases[] = {
            {"global.nil-loc","shared","txt","Docs",NULL},
            {"dev.nil-loc","only-en","txt","Docs",NULL},{"dev.empty-loc","only-en","txt","Docs",""},
            {"dev.en","only-en","txt","Docs","en"},{"dev.fr","only-en","txt","Docs","fr"},
            {"german-word","title","txt","Docs","German"},{"german-region","title","txt","Docs","de-DE"},
            {"base.explicit","base","txt","Docs","Base"},{"base.nil","base","txt","Docs",NULL},
            {"variant","variant","txt","Docs","de"},
            {"nil-name",NULL,"txt","Single","de"},{"empty-name","","txt","Single","de"},
            {"nil-both",NULL,NULL,"Single","de"},{"empty-both","","","Single","de"},
            {"leading-dot","title",".txt","Docs","de"},{"literal-extension","title.txt",NULL,"Docs","de"},
            {"nested-name","Nested/key","txt","Docs","de"},{"nil-dir","Docs/title","txt",NULL,"de"},
            {"case-upper","title","txt","Docs","DE"},
        };
        int hasPath = [bundle respondsToSelector:@selector(pathForResource:ofType:inDirectory:forLocalization:)];
        int hasURL = [bundle respondsToSelector:@selector(URLForResource:withExtension:subdirectory:localization:)];
        printf("selectors path=%d url=%d\n",hasPath,hasURL);
        if (!hasPath || !hasURL) return 3;
        for (unsigned i=0;i<sizeof(cases)/sizeof(cases[0]);++i) {
            NSString *name=s(cases[i].name), *ext=s(cases[i].ext), *dir=s(cases[i].dir), *loc=s(cases[i].loc);
            NSString *path=[bundle pathForResource:name ofType:ext inDirectory:dir forLocalization:loc];
            NSURL *url=[bundle URLForResource:name withExtension:ext subdirectory:dir localization:loc];
            printf("%s path=%s url=%s\n",cases[i].id,relative(path),relative([url path]));
        }
    }
    return 0;
}
