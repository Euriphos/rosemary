#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#include <stdio.h>
#include <string.h>

static const char *text(NSString *value) { return value ? value.UTF8String : "(nil)"; }
static void capture(NSString *catalog, NSString *key) {
    NSColor *color = [NSColor colorWithCatalogName:catalog colorName:key];
    printf("catalog=%s key=%s returned=%d",text(catalog),text(key),color!=nil);
    if (color) {
        printf(" class=%s",object_getClassName(color));
        if ([color respondsToSelector:@selector(type)]) printf(" type=%ld",(long)color.type);
        @try {
            printf(" labels=%s/%s",text(color.catalogNameComponent),text(color.colorNameComponent));
        } @catch (NSException *error) { printf(" labels-error=%s",text(error.name)); }
        if ([color respondsToSelector:@selector(colorUsingColorSpace:)] &&
            [NSColorSpace respondsToSelector:@selector(sRGBColorSpace)]) {
            NSColor *rgb = [color colorUsingColorSpace:[NSColorSpace sRGBColorSpace]];
            if (rgb) {
                CGFloat r=0, g=0, b=0, a=0;
                [rgb getRed:&r green:&g blue:&b alpha:&a];
                printf(" rgba=%.6f,%.6f,%.6f,%.6f",(double)r,(double)g,(double)b,(double)a);
            } else printf(" rgba=(nil)");
        }
    }
    putchar('\n'); fflush(stdout);
}
int main(int argc, char **argv) {
    if (argc != 2) return 64;
    @autoreleasepool {
        if (![NSColor respondsToSelector:@selector(colorWithCatalogName:colorName:)]) {
            puts("missing colorWithCatalogName:colorName:"); return 3;
        }
        NSAppearance *appearance = [NSAppearance appearanceNamed:strstr(argv[1],"dark")!=NULL ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua];
        if (appearance) [NSAppearance setCurrentAppearance:appearance];
        if (strstr(argv[1],"catalog")) {
            for (NSString *key in @[@"redColor",@"labelColor",@"textBackgroundColor",@"headerTextColor"]) capture(@"System",key);
            NSColor *c=NSColor.controlTextColor;
            @try { printf("localized=%s/%s\n",text(c.localizedCatalogNameComponent),text(c.localizedColorNameComponent)); }
            @catch (NSException *ex) { printf("localized exception=%s\n",text(ex.name)); }
            @try { NSColor *d=[c colorUsingColorSpaceName:NSNamedColorSpace]; printf("named=%s same=%d\n",d?object_getClassName(d):"(nil)",c==d); }
            @catch (NSException *ex) { printf("named exception=%s\n",text(ex.name)); }
            @try { NSColor *d=[c colorUsingColorSpace:nil]; printf("nil-space=%s same=%d\n",d?object_getClassName(d):"(nil)",c==d); }
            @catch (NSException *ex) { printf("nil-space exception=%s\n",text(ex.name)); }
            for (int modern=0;modern<=1;modern++) {
                NSArray *rows=modern ? NSColor.alternatingContentBackgroundColors : NSColor.controlAlternatingRowBackgroundColors;
                for(NSColor *d in rows){
                    printf("modern=%d row=%s type=%ld sameAsControl=%d",modern,object_getClassName(d),(long)d.type,d==NSColor.controlBackgroundColor);
                    if(d.type==NSColorTypeCatalog) printf(" name=%s",text(d.colorNameComponent));
                    NSColor *rgb=[d colorUsingColorSpace:NSColorSpace.sRGBColorSpace];
                    if(rgb) { CGFloat r,g,b,a; [rgb getRed:&r green:&g blue:&b alpha:&a]; printf(" rgba=%.6f,%.6f,%.6f,%.6f",(double)r,(double)g,(double)b,(double)a); }
                    puts("");
                }
            }
            return 0;
        }
        capture(@"System",@"controlAccentBlueColor");
        capture(@"System",@"controlTextColor");
        capture(@"System",@"RosemaryNoSuchColor");
        capture(@"RosemaryNoSuchCatalog",@"controlAccentBlueColor");
    }
    return 0;
}
