#import <Foundation/Foundation.h>
#import <CoreMedia/CoreMedia.h>
#import <VideoToolbox/VideoToolbox.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

static void aperture(NSDictionary *aperture, const char *label) {
    NSDictionary *ext=aperture ? @{(NSString *)kCMFormatDescriptionExtension_CleanAperture:aperture} : nil;
    CMVideoFormatDescriptionRef description=NULL;
    OSStatus rc=CMVideoFormatDescriptionCreate(NULL,kCMVideoCodecType_H264,640,480,(CFDictionaryRef)ext,&description);
    printf("%s create=%d",label,(int)rc);
    if (rc==0 && description) {
        for (int flip=0;flip<2;flip++) {
            CGRect r=CMVideoFormatDescriptionGetCleanAperture(description,flip);
            printf(" rect%d=%.3f,%.3f,%.3f,%.3f",flip,(double)r.origin.x,(double)r.origin.y,(double)r.size.width,(double)r.size.height);
        }
        CFRelease(description);
    }
    putchar('\n');fflush(stdout);
}
int main(int argc, char **argv) {
    if (argc!=2) return 64;
    @autoreleasepool {
        if (!strcmp(argv[1],"constructor")) {
            for (int i=0;i<6;i++) {
                OSType codec=i==0?0:i==5?'zzzz':kCMVideoCodecType_H264;
                int32_t w=i==1 ? 0 : i==2 ? -1 : 640, h=i==3 ? 0 : i==4 ? -1 : 480;
                CMVideoFormatDescriptionRef desc=(CMVideoFormatDescriptionRef)(uintptr_t)1;
                OSStatus status=CMVideoFormatDescriptionCreate(NULL,codec,w,h,NULL,&desc);
                printf("case=%d create=%d out=%s\n",i,(int)status,desc==(void *)(uintptr_t)1 ? "unchanged":desc?"object":"nil");
                if (!status && desc && desc!=(void *)(uintptr_t)1) CFRelease(desc);
            }
            OSStatus status=CMVideoFormatDescriptionCreate(NULL,kCMVideoCodecType_H264,640,480,NULL,NULL);
            printf("null output create=%d\n",(int)status);
        } else if (!strcmp(argv[1],"extension-types")) {
            for(id ext in @[@"wrong",@[@1],@42]) {
                CMVideoFormatDescriptionRef d=(void *)(uintptr_t)1;
                OSStatus status=CMVideoFormatDescriptionCreate(NULL,kCMVideoCodecType_H264,640,480,(CFDictionaryRef)ext,&d);
                printf("non-dictionary rc=%d out=%s\n",(int)status,d==(void *)(uintptr_t)1?"unchanged":d?"object":"nil");
                if(!status && d && d!=(void *)(uintptr_t)1) CFRelease(d);
            }
        } else if (!strcmp(argv[1],"aliases")) {
            void *cm=dlopen("/System/Library/Frameworks/CoreMedia.framework/CoreMedia", RTLD_LAZY);
            void *cv=dlopen("/System/Library/Frameworks/CoreVideo.framework/CoreVideo", RTLD_LAZY);
            const char *suffixes[]={"","Width","Height","HorizontalOffset","VerticalOffset","WidthRational","HeightRational","HorizontalOffsetRational","VerticalOffsetRational"};
            for(unsigned i=0;i<sizeof(suffixes)/sizeof(*suffixes);i++){
                char a[160],b[160];
                snprintf(a,sizeof(a),"kCMFormatDescription%s_CleanAperture%s",i?"Key":"Extension",suffixes[i]);
                snprintf(b,sizeof(b),"kCVImageBufferCleanAperture%sKey",suffixes[i]);
                CFStringRef *ca=cm?dlsym(cm,a):NULL, *cb=cv?dlsym(cv,b):NULL;
                printf("%s cm=%s cv=%s cells=%d objects=%d equal=%d\n", i?suffixes[i]:"Extension",
                    ca&&*ca?[(NSString *)*ca UTF8String]:"missing",cb&&*cb?[(NSString *)*cb UTF8String]:"missing",
                    ca&&cb&&ca==cb,ca&&cb&&*ca&&*ca==*cb,ca&&cb&&*ca&&*cb&&CFEqual(*ca,*cb));
            }
        } else if (!strcmp(argv[1],"rational")) {
            aperture(@{@"WidthAsRational":@[@600,@1],@"HeightAsRational":@[@440,@1],@"HorizontalOffsetAsRational":@[@3,@1],@"VerticalOffsetAsRational":@[@7,@1]}, "rational array");
            aperture(@{@"Width":@600,@"Height":@440,@"HorizontalOffsetAsRational":@[@3,@1],@"VerticalOffsetAsRational":@[@7,@1]}, "mixed rational");
        } else if (!strcmp(argv[1],"aperture")) {
            aperture(nil,"no extension");
            aperture(@{@"Width":@600,@"Height":@440,@"HorizontalOffset":@3,@"VerticalOffset":@7},"integer");
            aperture(@{@"Width":@630.5,@"Height":@470,@"HorizontalOffset":@(-1.25),@"VerticalOffset":@2.5},"fractional");
            aperture(@{@"Width":@600,@"Height":@440},"absent offsets");
            aperture(@{@"Width":@600,@"Height":@440,@"HorizontalOffset":@1000,@"VerticalOffset":@(-1000)},"outside");
            aperture(@{@"Width":@"600",@"Height":@440},"string width");
            aperture(@{@"Width":@YES,@"Height":@440},"boolean width");
        } else if (!strncmp(argv[1],"encode",6)) {
            const char *mode=argv[1];
            int width=strstr(mode,"zero") ? 0 : strstr(mode,"negative") ? -4 : 64;
            CMVideoCodecType codec=strstr(mode,"unknown") ? 'zzzz' : kCMVideoCodecType_H264;
            NSDictionary *spec=strstr(mode,"required")?@{(NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder:@YES}:strstr(mode,"optional")?@{(NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder:@NO}:nil;
            VTCompressionSessionRef session=(VTCompressionSessionRef)(uintptr_t)1;
            OSStatus status=VTCompressionSessionCreate(NULL,width,64,codec,(CFDictionaryRef)spec,NULL,NULL,NULL,NULL,&session);
            printf("create=%d out=%s\n",(int)status,session == (void *)(uintptr_t)1 ? "unchanged" : session ? "session" : "nil");
            if (!status && session && session!=(void *)(uintptr_t)1) { VTCompressionSessionInvalidate(session); CFRelease(session); }
        } else {
            void *lib=dlopen("/System/Library/Frameworks/VideoToolbox.framework/VideoToolbox",RTLD_LAZY);
            const char *key="kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder";
            CFStringRef *slot=lib ? dlsym(lib,key):NULL;
            CFStringRef *flat=dlsym(RTLD_DEFAULT,key);
            printf("require-hardware=%s same=%d\n",slot && *slot ? [(NSString *)*slot UTF8String]:"(missing)",slot && flat && *slot==*flat);
        }
        return 0;
    }
}
