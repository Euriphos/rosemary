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
            {"case-upper","title","txt","Docs","DE"},{"case-leaf","Title","txt","Docs","de"},
            {"case-ext","title","TXT","Docs","de"},{"case-dir","title","txt","dOcS","de"},
            {"empty-dot","",".","Single","de"},{"slash-empty","/","","Single","de"},
            {"internal-parent","title","txt","Docs/Nested/..","de"},{"lead-parent","title","txt","../Docs","de"},
            {"trailing-dot","title",".","Docs","de"},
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
        for (NSString *sibling in @[@"Probe.framework",@"Flat.bundle"]) {
            NSString *p=[[s(argv[1]) stringByDeletingLastPathComponent] stringByAppendingPathComponent:sibling];
            NSBundle *other=[NSBundle bundleWithPath:p];
            NSString *found=[other pathForResource:@"collide" ofType:@"txt" inDirectory:nil forLocalization:@"de"];
            const char *path=found ? [found UTF8String] : "(nil)";
            const char *suffix=strstr(path,[sibling UTF8String]);
            printf("%s bundle=%d found=%s\n",[sibling UTF8String],other!=nil,suffix ? suffix : path);
        }
    }
    return 0;
}
