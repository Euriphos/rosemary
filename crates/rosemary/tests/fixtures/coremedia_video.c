// Declarations rather than SDK headers, so the fixture also builds with the
// rootfs compiler used by Rosemary's Linux test environment.
#include <stddef.h>
#include <stdint.h>

typedef const void *CFTypeRef;
typedef const void *CFAllocatorRef;
typedef const void *CFDictionaryRef;
typedef void *CFMutableDictionaryRef;
typedef int32_t OSStatus;
typedef unsigned char Boolean;

typedef struct {
    double x;
    double y;
    double width;
    double height;
} CGRect;

extern char kCFTypeDictionaryKeyCallBacks;
extern char kCFTypeDictionaryValueCallBacks;
extern const CFTypeRef kCFBooleanTrue;
extern const CFTypeRef kCVImageBufferCleanApertureKey;
extern const CFTypeRef kCVImageBufferCleanApertureWidthKey;
extern const CFTypeRef kCVImageBufferCleanApertureHeightKey;
extern const CFTypeRef kCVImageBufferCleanApertureHorizontalOffsetKey;
extern const CFTypeRef kCVImageBufferCleanApertureVerticalOffsetKey;

int printf(const char *, ...);
CFMutableDictionaryRef CFDictionaryCreateMutable(
    CFAllocatorRef, long, const void *, const void *);
void CFDictionarySetValue(CFMutableDictionaryRef, const void *, const void *);
CFTypeRef CFDictionaryGetValue(CFDictionaryRef, const void *);
CFTypeRef CFNumberCreate(CFAllocatorRef, long, const void *);
Boolean CFNumberGetValue(CFTypeRef, long, void *);
CFTypeRef CFPropertyListCreateDeepCopy(CFAllocatorRef, CFTypeRef, unsigned long);
void CFRelease(CFTypeRef);

OSStatus CMVideoFormatDescriptionCreate(
    CFAllocatorRef, uint32_t, int32_t, int32_t, CFDictionaryRef, CFTypeRef *);
CGRect CMVideoFormatDescriptionGetCleanAperture(CFTypeRef, Boolean);
Boolean CMFormatDescriptionEqual(CFTypeRef, CFTypeRef);
CFTypeRef CMFormatDescriptionGetExtensions(CFTypeRef);

#define AVC1 ((uint32_t)'avc1')
#define NUMBER_DOUBLE 13
#define CHECK(c) do { \
    if (!(c)) { \
        printf("coremedia video check failed: %s\n", #c); \
        return 1; \
    } \
} while (0)

static CFTypeRef number(double value) {
    return CFNumberCreate(NULL, NUMBER_DOUBLE, &value);
}

static CFDictionaryRef clean_extensions(
    CFTypeRef width,
    CFTypeRef height,
    CFTypeRef horizontal,
    CFTypeRef vertical,
    CFMutableDictionaryRef *aperture_out) {
    CFMutableDictionaryRef aperture = CFDictionaryCreateMutable(
        NULL, 0, &kCFTypeDictionaryKeyCallBacks,
        &kCFTypeDictionaryValueCallBacks);
    CFDictionarySetValue(aperture, kCVImageBufferCleanApertureWidthKey, width);
    CFDictionarySetValue(aperture, kCVImageBufferCleanApertureHeightKey, height);
    CFDictionarySetValue(aperture, kCVImageBufferCleanApertureHorizontalOffsetKey, horizontal);
    CFDictionarySetValue(aperture, kCVImageBufferCleanApertureVerticalOffsetKey, vertical);
    CFMutableDictionaryRef extensions = CFDictionaryCreateMutable(
        NULL, 0, &kCFTypeDictionaryKeyCallBacks,
        &kCFTypeDictionaryValueCallBacks);
    CFDictionarySetValue(extensions, kCVImageBufferCleanApertureKey, aperture);
    *aperture_out = aperture;
    return extensions;
}

static CFDictionaryRef numeric_clean_extensions(
    double width,
    double height,
    double horizontal,
    double vertical,
    CFMutableDictionaryRef *aperture_out) {
    CFTypeRef values[] = {
        number(width), number(height), number(horizontal), number(vertical),
    };
    CFDictionaryRef extensions = clean_extensions(
        values[0], values[1], values[2], values[3], aperture_out);
    for (size_t i = 0; i < 4; ++i) CFRelease(values[i]);
    return extensions;
}

static int same_rect(CGRect value, double x, double y, double width, double height) {
    return value.x == x && value.y == y &&
           value.width == width && value.height == height;
}

int main(void) {
    CFMutableDictionaryRef aperture = NULL;
    CFDictionaryRef extensions = numeric_clean_extensions(
        600.0, 400.0, 10.0, 20.0, &aperture);

    // The public CoreFoundation primitive used by Apple's format-description
    // constructor must make a distinct nested copy.
    CFDictionaryRef copied = CFPropertyListCreateDeepCopy(NULL, extensions, 0);
    CHECK(copied != NULL && copied != extensions);
    CFDictionaryRef copied_aperture = CFDictionaryGetValue(
        copied, kCVImageBufferCleanApertureKey);
    CHECK(copied_aperture != NULL && copied_aperture != aperture);

    CFTypeRef description = NULL;
    CHECK(CMVideoFormatDescriptionCreate(
              NULL, AVC1, 640, 480, extensions, &description) == 0);
    CHECK(description != NULL);
    CHECK(same_rect(
        CMVideoFormatDescriptionGetCleanAperture(description, 1),
        30.0, 60.0, 600.0, 400.0));
    CHECK(same_rect(
        CMVideoFormatDescriptionGetCleanAperture(description, 0),
        30.0, 20.0, 600.0, 400.0));

    // Mutating the caller's nested dictionary must not affect either deep copy.
    CFTypeRef replacement = number(100.0);
    CFDictionarySetValue(aperture, kCVImageBufferCleanApertureWidthKey, replacement);
    CFRelease(replacement);
    CHECK(same_rect(
        CMVideoFormatDescriptionGetCleanAperture(description, 1),
        30.0, 60.0, 600.0, 400.0));
    double copied_width = 0.0;
    CHECK(CFNumberGetValue(
        CFDictionaryGetValue(copied_aperture, kCVImageBufferCleanApertureWidthKey),
        NUMBER_DOUBLE, &copied_width));
    CHECK(copied_width == 600.0);

    CFMutableDictionaryRef same_aperture = NULL;
    CFDictionaryRef same_extensions = numeric_clean_extensions(
        600.0, 400.0, 10.0, 20.0, &same_aperture);
    CFTypeRef same = NULL;
    CFTypeRef different_dimensions = NULL;
    CHECK(CMVideoFormatDescriptionCreate(
              NULL, AVC1, 640, 480, same_extensions, &same) == 0);
    CHECK(CMVideoFormatDescriptionCreate(
              NULL, AVC1, 641, 480, same_extensions,
              &different_dimensions) == 0);
    CHECK(CMFormatDescriptionEqual(description, same));
    CHECK(!CMFormatDescriptionEqual(description, different_dimensions));

    CFMutableDictionaryRef bad_aperture = NULL;
    CFDictionaryRef bad_extensions = numeric_clean_extensions(
        600.0, 400.0, 21.0, 0.0, &bad_aperture);
    CFTypeRef bad = NULL;
    CHECK(CMVideoFormatDescriptionCreate(
              NULL, AVC1, 640, 480, bad_extensions, &bad) == 0);
    CHECK(same_rect(
        CMVideoFormatDescriptionGetCleanAperture(bad, 1),
        0.0, 0.0, 640.0, 480.0));

    CFMutableDictionaryRef boolean_aperture = NULL;
    CFTypeRef height = number(400.0);
    CFTypeRef zero_a = number(0.0);
    CFTypeRef zero_b = number(0.0);
    CFDictionaryRef boolean_extensions = clean_extensions(
        kCFBooleanTrue, height, zero_a, zero_b, &boolean_aperture);
    CFRelease(height);
    CFRelease(zero_a);
    CFRelease(zero_b);
    CFTypeRef boolean_width = NULL;
    CHECK(CMVideoFormatDescriptionCreate(
              NULL, AVC1, 640, 480, boolean_extensions,
              &boolean_width) == 0);
    CHECK(same_rect(
        CMVideoFormatDescriptionGetCleanAperture(boolean_width, 1),
        0.0, 0.0, 640.0, 480.0));

    CFTypeRef no_extensions = NULL;
    CHECK(CMVideoFormatDescriptionCreate(
              NULL, AVC1, 320, 240, NULL, &no_extensions) == 0);
    CHECK(CMFormatDescriptionGetExtensions(no_extensions) == NULL);
    CFTypeRef cleared = (CFTypeRef)(uintptr_t)1;
    CHECK(CMVideoFormatDescriptionCreate(
              NULL, 0, 1, 1, NULL, &cleared) == -12710);
    CHECK(cleared == NULL);

    CFRelease(copied);
    CFRelease(description);
    CFRelease(extensions);
    CFRelease(aperture);
    CFRelease(same);
    CFRelease(different_dimensions);
    CFRelease(same_extensions);
    CFRelease(same_aperture);
    CFRelease(bad);
    CFRelease(bad_extensions);
    CFRelease(bad_aperture);
    CFRelease(boolean_width);
    CFRelease(boolean_extensions);
    CFRelease(boolean_aperture);
    CFRelease(no_extensions);
    printf("coremedia video ok\n");
    return 0;
}
