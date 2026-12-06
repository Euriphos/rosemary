#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#import <CoreGraphics/CoreGraphics.h>
#include <stdio.h>
#include <string.h>

static void samples(NSBitmapImageRep *rep, NSString *label, NSInteger x, NSInteger y) {
    NSUInteger sample[5] = {999,999,999,999,999};
    [rep getPixel:sample atX:x y:y];
    printf("%s samples=%lu,%lu,%lu,%lu tail=%lu\n", label.UTF8String,
        (unsigned long)sample[0],(unsigned long)sample[1],(unsigned long)sample[2],
        (unsigned long)sample[3],(unsigned long)sample[4]);
}
static NSBitmapImageRep *electron(void) {
    return [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL pixelsWide:1 pixelsHigh:1
        bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES isPlanar:NO
        colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:4 bitsPerPixel:32];
}
static int raw(void) {
    NSBitmapImageRep *rep=electron();
    if (!rep || !rep.bitmapData) return 2;
    memcpy(rep.bitmapData,(const unsigned char[]){17,34,51,128},4);
    samples(rep,@"premultiplied raw",0,0);
    NSGraphicsContext *ctx=[NSGraphicsContext graphicsContextWithBitmapImageRep:rep];
    CGContextRef port=(CGContextRef)[ctx graphicsPort];
    printf("context=%d port=%d\n",ctx!=nil,port!=NULL);
    if (!port) return 3;
    CGContextSetRGBFillColor(port,1,0,0,1);
    CGContextFillRect(port,CGRectMake(0,0,1,1));
    CGContextFlush(port);
    samples(rep,@"opaque red",0,0);
    printf("underlying=%u,%u,%u,%u\n",rep.bitmapData[0],rep.bitmapData[1],rep.bitmapData[2],rep.bitmapData[3]);
    return 0;
}
static int theme(int dark, int large) {
    [NSAppearance setCurrentAppearance:[NSAppearance appearanceNamed:dark ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua]];
    NSBitmapImageRep *rep=electron();
    if (!rep || !rep.bitmapData) return 2;
    if (large) rep=[[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL pixelsWide:5 pixelsHigh:5 bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:20 bitsPerPixel:32];
    memset(rep.bitmapData,0,large ? 100 : 4);
    NSGraphicsContext *ctx=[NSGraphicsContext graphicsContextWithBitmapImageRep:rep];
    CGContextRef port=(CGContextRef)[ctx graphicsPort];
    if (!port) return 3;
    HIRect rect=CGRectMake(0,0,large ? 5 : 1,large ? 5 : 1);
    HIThemeMenuDrawInfo info={0};
    info.version=0; info.menuType=1;
    OSStatus rc=HIThemeDrawMenuBackground(&rect,&info,port,1);
    printf("theme status=%d\n",(int)rc);
    samples(rep,@"menu background",0,0);
    if(large) { samples(rep,@"center",2,2); samples(rep,@"opposite",4,4); }
    return 0;
}
static int padded(int odd) {
    unsigned char storage[32]={0};
    unsigned char *planes[5]={storage};
    NSBitmapImageRep *rep=[[NSBitmapImageRep alloc] initWithBitmapDataPlanes:planes pixelsWide:2 pixelsHigh:2 bitsPerSample:8 samplesPerPixel:3 hasAlpha:NO isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bitmapFormat:NSBitmapFormatAlphaFirst bytesPerRow:12 bitsPerPixel:(odd ? 28 : 32)];
    printf("bitmap=%d\n",rep!=nil);
    if (!rep) return 0;
    memcpy(storage+16,(const unsigned char[]){238,34,56,78},4);
    samples(rep,@"padded",1,1);
    return 0;
}
static int outside(void) {
    unsigned char storage[64]={0};
    unsigned char *planes[5]={storage+16};
    NSBitmapImageRep *rep=[[NSBitmapImageRep alloc] initWithBitmapDataPlanes:planes pixelsWide:1 pixelsHigh:1 bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:4 bitsPerPixel:32];
    if(!rep) return 2;
    for(NSInteger x=-1;x<=1;x+=2) {
        NSUInteger p[4]={999,999,999,999};
        @try { [rep getPixel:p atX:x y:0]; printf("outside %ld touched=%d\n",(long)x,p[0]!=999 || p[1]!=999 || p[2]!=999 || p[3]!=999); }
        @catch(NSException *ex) { printf("outside %ld exception=%s\n",(long)x,ex.name.UTF8String); }
    }
    return 0;
}
int main(int argc,char **argv) {
    if(argc!=2) return 64;
    @autoreleasepool {
        if(!strcmp(argv[1],"raw")) return raw();
        if(!strcmp(argv[1],"padded") || !strcmp(argv[1],"odd")) {
            @try { return padded(!strcmp(argv[1],"odd")); }
            @catch(NSException *ex) { printf("layout exception=%s\n",ex.name.UTF8String); return 0; }
        }
        if(!strcmp(argv[1],"outside")) return outside();
        return theme(strstr(argv[1],"dark")!=NULL,strstr(argv[1],"large")!=NULL);
    }
}
