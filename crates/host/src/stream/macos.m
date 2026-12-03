// The native half of the macOS host. Captured IOSurfaces stay in Core Video
// from ScreenCaptureKit to VideoToolbox. Only compressed bytes cross into Rust.
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
#import <mach/mach_time.h>
#import <string.h>

API_AVAILABLE(macos(12.3))
@interface LowlatCapture : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    SCStream *stream;
    NSCondition *ready;
    CVPixelBufferRef latest;
    uint64_t presented;
    BOOL stopped;
}
@end

@implementation LowlatCapture
- (void)stream:(SCStream *)source didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sample)) return;
    NSArray<NSDictionary *> *attachments =
        (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSDictionary *info = attachments.firstObject;
    NSNumber *status = info[SCStreamFrameInfoStatus];
    CVPixelBufferRef pixel = CMSampleBufferGetImageBuffer(sample);
    if (!pixel || !status || status.integerValue != SCFrameStatusComplete) return;

    [ready lock];
    if (latest) CVPixelBufferRelease(latest);
    latest = CVPixelBufferRetain(pixel);
    presented = [info[SCStreamFrameInfoDisplayTime] unsignedLongLongValue];
    [ready signal];
    [ready unlock];
}

- (void)stream:(SCStream *)source didStopWithError:(NSError *)error {
    fprintf(stderr, "ScreenCaptureKit stopped: %s\n", error.localizedDescription.UTF8String);
    [ready lock];
    stopped = YES;
    [ready signal];
    [ready unlock];
}

- (void)dealloc {
    if (latest) CVPixelBufferRelease(latest);
}
@end

static dispatch_time_t start_deadline(void) {
    return dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC);
}

bool lowlat_mac_capture_authorized(bool request) {
    if (@available(macOS 12.3, *)) {
        return request ? CGRequestScreenCaptureAccess() : CGPreflightScreenCaptureAccess();
    }
    return false;
}

void *lowlat_mac_capture_open(uint32_t display, uint32_t width, uint32_t height, uint32_t fps) {
    if (@available(macOS 12.3, *)) {
        @autoreleasepool {
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            __block SCShareableContent *content;
            __block NSError *failure;
            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                onScreenWindowsOnly:YES completionHandler:^(SCShareableContent *found, NSError *error) {
                    content = found;
                    failure = error;
                    dispatch_semaphore_signal(done);
                }];
            if (dispatch_semaphore_wait(done, start_deadline())) {
                fprintf(stderr, "ScreenCaptureKit display enumeration timed out\n");
                return NULL;
            }
            if (failure) {
                fprintf(stderr, "ScreenCaptureKit displays: %s\n", failure.localizedDescription.UTF8String);
                return NULL;
            }

            SCDisplay *selected = nil;
            for (SCDisplay *candidate in content.displays) {
                if (candidate.displayID == display) {
                    selected = candidate;
                    break;
                }
            }
            if (!selected) return NULL;

            SCStreamConfiguration *config = [SCStreamConfiguration new];
            config.width = width;
            config.height = height;
            config.minimumFrameInterval = CMTimeMake(1, fps);
            config.queueDepth = 3;
            config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
            config.colorSpaceName = kCGColorSpaceITUR_709;
            config.colorMatrix = kCVImageBufferYCbCrMatrix_ITU_R_709_2;
            config.showsCursor = YES;
            if (@available(macOS 14.0, *)) {
                config.captureResolution = SCCaptureResolutionBest;
            }

            LowlatCapture *capture = [LowlatCapture new];
            capture->ready = [NSCondition new];
            SCContentFilter *filter = [[SCContentFilter alloc]
                initWithDisplay:selected excludingWindows:@[]];
            capture->stream = [[SCStream alloc] initWithFilter:filter configuration:config delegate:capture];
            dispatch_queue_attr_t qos = dispatch_queue_attr_make_with_qos_class(
                DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INTERACTIVE, 0);
            dispatch_queue_t queue = dispatch_queue_create("lowlat.screen", qos);
            NSError *error = nil;
            if (![capture->stream addStreamOutput:capture type:SCStreamOutputTypeScreen
                              sampleHandlerQueue:queue error:&error]) {
                fprintf(stderr, "ScreenCaptureKit output: %s\n", error.localizedDescription.UTF8String);
                return NULL;
            }

            dispatch_semaphore_t started = dispatch_semaphore_create(0);
            [capture->stream startCaptureWithCompletionHandler:^(NSError *result) {
                failure = result;
                dispatch_semaphore_signal(started);
            }];
            bool timed_out = dispatch_semaphore_wait(started, start_deadline()) != 0;
            if (timed_out || failure) {
                fprintf(stderr, "ScreenCaptureKit start: %s\n",
                        timed_out ? "timed out" : failure.localizedDescription.UTF8String);
                [capture->stream removeStreamOutput:capture type:SCStreamOutputTypeScreen error:NULL];
                [capture->stream stopCaptureWithCompletionHandler:nil];
                return NULL;
            }
            return (__bridge_retained void *)capture;
        }
    }
    return NULL;
}

void lowlat_mac_capture_close(void *handle) {
    if (@available(macOS 12.3, *)) {
        @autoreleasepool {
            LowlatCapture *capture = (__bridge_transfer LowlatCapture *)handle;
            [capture->stream removeStreamOutput:capture type:SCStreamOutputTypeScreen error:NULL];
            [capture->stream stopCaptureWithCompletionHandler:nil];
        }
    }
}

bool lowlat_mac_capture_live(void *handle) {
    if (@available(macOS 12.3, *)) {
        LowlatCapture *capture = (__bridge LowlatCapture *)handle;
        [capture->ready lock];
        bool live = !capture->stopped;
        [capture->ready unlock];
        return live;
    }
    return false;
}

bool lowlat_mac_capture_wait(void *handle, uint32_t milliseconds) {
    if (@available(macOS 12.3, *)) {
        @autoreleasepool {
            LowlatCapture *capture = (__bridge LowlatCapture *)handle;
            [capture->ready lock];
            if (!capture->latest) {
                NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:milliseconds / 1000.0];
                [capture->ready waitUntilDate:deadline];
            }
            bool has_frame = capture->latest != NULL;
            [capture->ready unlock];
            return has_frame;
        }
    }
    return false;
}

CVPixelBufferRef lowlat_mac_capture_take(void *handle, uint64_t *age_ns) {
    if (@available(macOS 12.3, *)) {
        LowlatCapture *capture = (__bridge LowlatCapture *)handle;
        [capture->ready lock];
        CVPixelBufferRef pixel = capture->latest;
        capture->latest = NULL;
        uint64_t presented = capture->presented;
        [capture->ready unlock];

        *age_ns = 0;
        if (pixel && presented) {
            uint64_t now = mach_absolute_time();
            if (now >= presented) {
                mach_timebase_info_data_t scale;
                mach_timebase_info(&scale);
                *age_ns = (__uint128_t)(now - presented) * scale.numer / scale.denom;
            }
        }
        return pixel;
    }
    return NULL;
}

// This queue is consumed in submit order even if the driver's callbacks
// arrive on different threads. A token identifies the submission, so a
// late callback cannot write into a slot reused after a synchronous drop.
enum { ENCODE_DEPTH = 2, ENCODE_FULL = 1, ENCODE_PENDING = 1, ENCODE_DROPPED = 2 };
typedef struct {
    CMSampleBufferRef sample;
    OSStatus failure;
    dispatch_time_t deadline;
    uintptr_t token;
    bool ready, keyframe;
} LowlatPicture;

@interface LowlatEncoder : NSObject {
@public
    VTCompressionSessionRef session;
    NSCondition *changed;
    LowlatPicture slots[ENCODE_DEPTH];
    size_t first, count;
    uintptr_t sequence;
    uint32_t width, height, fps;
    CMTime started;
}
@end

@implementation LowlatEncoder
- (void)dealloc {
    if (session) {
        VTCompressionSessionInvalidate(session);
        CFRelease(session);
    }
    for (size_t i = 0; i < ENCODE_DEPTH; ++i) {
        if (slots[i].sample) CFRelease(slots[i].sample);
    }
}
@end

static void encoded(void *context, void *submission, OSStatus status, VTEncodeInfoFlags flags,
                    CMSampleBufferRef sample) {
    LowlatEncoder *encoder = (__bridge LowlatEncoder *)context;
    uintptr_t token = (uintptr_t)submission;
    [encoder->changed lock];
    for (size_t i = 0; i < ENCODE_DEPTH; ++i) {
        LowlatPicture *slot = &encoder->slots[i];
        if (slot->token != token || slot->ready) continue;
        slot->failure = status ?: ((flags & kVTEncodeInfo_FrameDropped) ? ENCODE_DROPPED :
                                   (!sample ? kVTVideoEncoderMalfunctionErr : 0));
        if (!slot->failure) {
            CFRetain(sample);
            slot->sample = sample;
        }
        slot->ready = true;
        [encoder->changed signal];
        break;
    }
    [encoder->changed unlock];
}

static OSStatus set_number(VTCompressionSessionRef session, CFStringRef key, int64_t value) {
    CFNumberRef number = CFNumberCreate(NULL, kCFNumberSInt64Type, &value);
    OSStatus status = VTSessionSetProperty(session, key, number);
    CFRelease(number);
    return status;
}

void *lowlat_mac_encoder_open(uint32_t width, uint32_t height, uint32_t fps, uint32_t bitrate,
                              bool hevc, bool fast, int32_t *error) {
    @autoreleasepool {
        LowlatEncoder *encoder = [LowlatEncoder new];
        encoder->changed = [NSCondition new];
        encoder->width = width;
        encoder->height = height;
        encoder->fps = fps;
        encoder->started = CMClockGetTime(CMClockGetHostTimeClock());

        NSMutableDictionary *spec = [@{
            (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: @YES,
        } mutableCopy];
        // Apple's dedicated low-latency mode is for H.264. HEVC still runs
        // real-time with reordering disabled and the frame backlog bounded.
        if (@available(macOS 11.3, *)) {
            if (!hevc) {
                spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = @YES;
            }
        }
        NSDictionary *pixel = @{
            (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (__bridge NSString *)kCVPixelBufferWidthKey: @(width),
            (__bridge NSString *)kCVPixelBufferHeightKey: @(height),
            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
        };
        *error = VTCompressionSessionCreate(NULL, width, height,
            hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264,
            (__bridge CFDictionaryRef)spec, (__bridge CFDictionaryRef)pixel, NULL,
            encoded, (__bridge void *)encoder, &encoder->session);
        if (*error && spec.count > 1) {
            // Some hardware only supports the real-time mode.
            if (@available(macOS 11.3, *)) {
                [spec removeObjectForKey:(__bridge NSString *)kVTVideoEncoderSpecification_EnableLowLatencyRateControl];
            }
            *error = VTCompressionSessionCreate(NULL, width, height, kCMVideoCodecType_H264,
                (__bridge CFDictionaryRef)spec, (__bridge CFDictionaryRef)pixel, NULL,
                encoded, (__bridge void *)encoder, &encoder->session);
        }
        if (*error) return NULL;

        VTCompressionSessionRef session = encoder->session;
        const char *setting = "RealTime";
        *error = VTSessionSetProperty(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
        if (!*error) {
            setting = "AllowFrameReordering";
            *error = VTSessionSetProperty(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
        }
        if (!*error) {
            setting = "ProfileLevel";
            *error = VTSessionSetProperty(session, kVTCompressionPropertyKey_ProfileLevel,
                hevc ? kVTProfileLevel_HEVC_Main_AutoLevel : kVTProfileLevel_H264_High_AutoLevel);
        }
        if (!*error) {
            setting = "ExpectedFrameRate";
            *error = set_number(session, kVTCompressionPropertyKey_ExpectedFrameRate, fps);
        }
        if (!*error) {
            setting = "AverageBitRate";
            *error = set_number(session, kVTCompressionPropertyKey_AverageBitRate, bitrate);
        }
        if (*error) {
            fprintf(stderr, "VideoToolbox %s: %d\n", setting, *error);
            return NULL;
        }

        // Optional properties vary by hardware generation.
        set_number(session, kVTCompressionPropertyKey_MaxFrameDelayCount, 1);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                             fast ? kCFBooleanTrue : kCFBooleanFalse);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2);
        *error = VTCompressionSessionPrepareToEncodeFrames(session);
        if (*error) return NULL;

        CFTypeRef hardware = NULL;
        *error = VTSessionCopyProperty(session,
            kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, NULL, &hardware);
        bool accelerated = hardware && CFEqual(hardware, kCFBooleanTrue);
        if (hardware) CFRelease(hardware);
        // Some hardware encoders omit this optional property. The required
        // hardware specification still prevents software session creation.
        if (*error != kVTPropertyNotSupportedErr && (*error || !accelerated)) {
            *error = *error ?: kVTCouldNotCreateInstanceErr;
            return NULL;
        }
        *error = 0;
        return (__bridge_retained void *)encoder;
    }
}

void lowlat_mac_encoder_close(void *handle) {
    @autoreleasepool {
        LowlatEncoder *encoder = (__bridge_transfer LowlatEncoder *)handle;
        // Quiesce the callbacks while their refCon is still alive.
        VTCompressionSessionInvalidate(encoder->session);
        CFRelease(encoder->session);
        encoder->session = NULL;
    }
}

int32_t lowlat_mac_encoder_bitrate(void *handle, uint32_t bitrate) {
    LowlatEncoder *encoder = (__bridge LowlatEncoder *)handle;
    return set_number(encoder->session, kVTCompressionPropertyKey_AverageBitRate, bitrate);
}

int32_t lowlat_mac_encoder_submit(void *handle, CVPixelBufferRef pixel, bool keyframe) {
    LowlatEncoder *encoder = (__bridge LowlatEncoder *)handle;
    if (encoder->count == ENCODE_DEPTH) return ENCODE_FULL;
    LowlatPicture *slot = &encoder->slots[(encoder->first + encoder->count) % ENCODE_DEPTH];
    uintptr_t token = ++encoder->sequence;
    [encoder->changed lock];
    slot->deadline = dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC);
    slot->keyframe = keyframe;
    slot->token = token;
    [encoder->changed unlock];
    CMTime duration = CMTimeMake(1, encoder->fps);
    CMTime time = CMTimeSubtract(CMClockGetTime(CMClockGetHostTimeClock()), encoder->started);
    const void *key = kVTEncodeFrameOptionKey_ForceKeyFrame;
    const void *value = kCFBooleanTrue;
    CFDictionaryRef options = keyframe ? CFDictionaryCreate(NULL, &key, &value, 1,
        &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks) : NULL;
    VTEncodeInfoFlags flags = 0;
    OSStatus status = VTCompressionSessionEncodeFrame(encoder->session, pixel, time, duration,
                                                       options, (void *)token, &flags);
    if (options) CFRelease(options);
    if (status) {
        [encoder->changed lock];
        if (slot->sample) CFRelease(slot->sample);
        *slot = (LowlatPicture){};
        [encoder->changed unlock];
    } else {
        encoder->count++;
        // A synchronous drop may supply only return flags.
        if (flags & kVTEncodeInfo_FrameDropped) {
            [encoder->changed lock];
            if (!slot->ready) {
                slot->failure = ENCODE_DROPPED;
                slot->ready = true;
            }
            [encoder->changed unlock];
        }
    }
    return status;
}

int32_t lowlat_mac_encoder_synthetic(void *handle, const uint8_t *y, size_t y_stride,
                                   const uint8_t *uv, size_t uv_stride, bool keyframe) {
    LowlatEncoder *encoder = (__bridge LowlatEncoder *)handle;
    if (encoder->count == ENCODE_DEPTH) return ENCODE_FULL;
    CVPixelBufferRef pixel = NULL;
    CVPixelBufferPoolRef pool = VTCompressionSessionGetPixelBufferPool(encoder->session);
    if (!pool) return kVTCouldNotCreateInstanceErr;
    CVReturn status = CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &pixel);
    if (status) return status;

    status = CVPixelBufferLockBaseAddress(pixel, 0);
    if (!status) {
        const uint8_t *sources[] = { y, uv };
        size_t strides[] = { y_stride, uv_stride };
        for (size_t plane = 0; plane < 2; ++plane) {
            uint8_t *dest = CVPixelBufferGetBaseAddressOfPlane(pixel, plane);
            size_t dest_stride = CVPixelBufferGetBytesPerRowOfPlane(pixel, plane);
            size_t rows = plane == 0 ? encoder->height : encoder->height / 2;
            for (size_t row = 0; row < rows; ++row) {
                memcpy(dest + row * dest_stride, sources[plane] + row * strides[plane], encoder->width);
            }
        }
        CVPixelBufferUnlockBaseAddress(pixel, 0);
        status = lowlat_mac_encoder_submit(handle, pixel, keyframe);
    }
    CVPixelBufferRelease(pixel);
    return status;
}

int32_t lowlat_mac_encoder_poll(void *handle, CMSampleBufferRef *sample, bool *requested_keyframe) {
    LowlatEncoder *encoder = (__bridge LowlatEncoder *)handle;
    if (!encoder->count) return ENCODE_PENDING;
    LowlatPicture *slot = &encoder->slots[encoder->first];
    [encoder->changed lock];
    // Leave a failed slot at the head. A drop completes normally and
    // advances the queue without supplying an access unit.
    int32_t status = slot->ready ? slot->failure :
        (dispatch_time(DISPATCH_TIME_NOW, 0) >= slot->deadline ? kVTVideoEncoderMalfunctionErr : ENCODE_PENDING);
    if (!status || status == ENCODE_DROPPED) {
        *sample = slot->sample;
        *requested_keyframe = slot->keyframe;
        *slot = (LowlatPicture){};
        encoder->first = (encoder->first + 1) % ENCODE_DEPTH;
        encoder->count--;
    }
    [encoder->changed unlock];
    return status;
}

void lowlat_mac_encoder_wait(void *handle, double seconds) {
    @autoreleasepool {
        LowlatEncoder *encoder = (__bridge LowlatEncoder *)handle;
        [encoder->changed lock];
        if (encoder->count && !encoder->slots[encoder->first].ready) {
            [encoder->changed waitUntilDate:[NSDate dateWithTimeIntervalSinceNow:seconds]];
        }
        [encoder->changed unlock];
    }
}

bool lowlat_mac_sample_keyframe(CMSampleBufferRef sample) {
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
    return !attachments || !CFArrayGetCount(attachments) ||
        CFDictionaryGetValue(CFArrayGetValueAtIndex(attachments, 0),
                             kCMSampleAttachmentKey_NotSync) != kCFBooleanTrue;
}

typedef struct {
    uint32_t id, width, height, hz;
    int32_t x, y;
    uint32_t points_wide, points_high;
} LowlatDisplay;

bool lowlat_mac_display(uint32_t id, LowlatDisplay *display) {
    if (!CGDisplayIsActive(id) || CGDisplayIsAsleep(id)) return false;
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(id);
    if (!mode) return false;
    CGRect bounds = CGDisplayBounds(id);
    double hz = CGDisplayModeGetRefreshRate(mode);
    *display = (LowlatDisplay){
        .id = id,
        .width = CGDisplayModeGetPixelWidth(mode),
        .height = CGDisplayModeGetPixelHeight(mode),
        .hz = hz > 0 ? (uint32_t)(hz + 0.5) : 0,
        .x = bounds.origin.x,
        .y = bounds.origin.y,
        .points_wide = bounds.size.width,
        .points_high = bounds.size.height,
    };
    CGDisplayModeRelease(mode);
    // Use the orientation of the desktop image. Some display modes
    // describe the underlying panel in its unrotated orientation.
    if ((display->width > display->height && bounds.size.width < bounds.size.height) ||
        (display->width < display->height && bounds.size.width > bounds.size.height)) {
        uint32_t width = display->width;
        display->width = display->height;
        display->height = width;
    }
    return display->width >= 2 && display->height >= 2;
}

// Include 1x alternatives to the default HiDPI modes, so a request for a
// smaller pixel raster can select the display's actual low-resolution mode.
CFArrayRef lowlat_mac_display_modes(uint32_t id) {
    @autoreleasepool {
        NSDictionary *options = @{
            (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES,
        };
        return CGDisplayCopyAllDisplayModes(id, (__bridge CFDictionaryRef)options);
    }
}
