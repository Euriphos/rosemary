#import <CoreGraphics/CoreGraphics.h>
#import <CoreFoundation/CoreFoundation.h>
#include <stdio.h>
#include <string.h>

static void check(CGColorSpaceRef space,const char *label) {
    if(!space) { printf("%s space=nil\n",label); return; }
    CFDataRef a=CGColorSpaceCopyICCProfile(space), b=CGColorSpaceCopyICCData(space);
    const UInt8 *p=a ? CFDataGetBytePtr(a):NULL;
    CFIndex len=a ? CFDataGetLength(a):0;
    printf("%s profile=%d data=%d equal=%d",label,!!a,!!b,a && b && CFEqual(a,b));
    if(p && len>=128) {
        printf(" sig=%.4s/%.4s/%.4s",p+16,p+20,p+36);
        unsigned size=(unsigned)p[0]<<24 | (unsigned)p[1]<<16 | (unsigned)p[2]<<8 | p[3];
        printf(" sizeOK=%d",size==(unsigned)len);
    }
    putchar('\n');
    if(a)CFRelease(a); if(b)CFRelease(b);
    CGColorSpaceRelease(space);
}
int main(void) {
    check(CGColorSpaceCreateDeviceRGB(),"deviceRGB");
    check(CGColorSpaceCreateWithName(kCGColorSpaceSRGB),"sRGB");
    check(CGColorSpaceCreateDeviceGray(),"deviceGray");
    check(CGColorSpaceCreatePattern(NULL),"pattern");
    return 0;
}
