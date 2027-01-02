// AVFoundation camera bridge for macOS (Intel x86_64 and Apple Silicon arm64).
// Uses ARC, zero external dependencies, double-buffered NV21 reuse, and
// non-blocking pulls from a dedicated serial capture queue.
#import <AVFoundation/AVFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void set_err(char *buf, int cap, const char *msg) {
    if (!buf || cap <= 0) return;
    snprintf(buf, (size_t)cap, "%s", msg ? msg : "camera error");
}

static NSArray<AVCaptureDevice *> *td_devices(void) {
    NSMutableArray<AVCaptureDeviceType> *types = [NSMutableArray array];
    [types addObject:AVCaptureDeviceTypeBuiltInWideAngleCamera];
#if defined(__MAC_14_0) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 140000
    if (@available(macOS 14.0, *)) {
        [types addObject:AVCaptureDeviceTypeExternal];
    } else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [types addObject:AVCaptureDeviceTypeExternalUnknown];
#pragma clang diagnostic pop
    }
#else
    [types addObject:AVCaptureDeviceTypeExternalUnknown];
#endif
    AVCaptureDeviceDiscoverySession *sess = [AVCaptureDeviceDiscoverySession
        discoverySessionWithDeviceTypes:types
                              mediaType:AVMediaTypeVideo
                               position:AVCaptureDevicePositionUnspecified];
    return sess.devices ?: @[];
}

int32_t td_cam_count(void) {
    @autoreleasepool {
        AVAuthorizationStatus st = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
        if (st == AVAuthorizationStatusDenied || st == AVAuthorizationStatusRestricted) {
            return 0;
        }
        return (int32_t)[td_devices() count];
    }
}

int32_t td_cam_info(
    int32_t index,
    char *name_buf, int32_t name_cap,
    int32_t *front, int32_t *orientation,
    uint32_t *sizes_wh, int32_t sizes_cap,
    uint32_t *max_fps, int32_t *autofocus
) {
    @autoreleasepool {
        NSArray<AVCaptureDevice *> *devs = td_devices();
        if (index < 0 || (NSUInteger)index >= [devs count]) return -1;
        AVCaptureDevice *dev = devs[(NSUInteger)index];
        if (name_buf && name_cap > 0) {
            const char *utf8 = [[dev localizedName] UTF8String] ?: "Camera";
            snprintf(name_buf, (size_t)name_cap, "%s", utf8);
        }
        if (front) {
            *front = (dev.position == AVCaptureDevicePositionBack) ? 0 : 1;
        }
        if (orientation) *orientation = 0;
        if (autofocus) {
            *autofocus = [dev isFocusModeSupported:AVCaptureFocusModeContinuousAutoFocus] ||
                         [dev isFocusModeSupported:AVCaptureFocusModeAutoFocus] ? 1 : 0;
        }
        uint32_t best_fps = 1;
        int32_t n_sizes = 0;
        uint32_t want[2][2] = {{640, 480}, {1280, 720}};
        int found_want[2] = {0, 0};

        for (AVCaptureDeviceFormat *fmt in dev.formats) {
            CMVideoDimensions d = CMVideoFormatDescriptionGetDimensions(fmt.formatDescription);
            if (d.width < 16 || d.height < 16 || (d.width & 1) || (d.height & 1)) continue;
            for (AVFrameRateRange *r in fmt.videoSupportedFrameRateRanges) {
                uint32_t f = (uint32_t)(r.maxFrameRate + 0.5);
                if (f > best_fps) best_fps = f;
            }
            for (int k = 0; k < 2; k++) {
                if ((uint32_t)d.width == want[k][0] && (uint32_t)d.height == want[k][1]) {
                    found_want[k] = 1;
                }
            }
        }
        for (int k = 0; k < 2 && n_sizes < sizes_cap; k++) {
            if (found_want[k]) {
                sizes_wh[n_sizes * 2] = want[k][0];
                sizes_wh[n_sizes * 2 + 1] = want[k][1];
                n_sizes++;
            }
        }
        // If neither 640x480 nor 1280x720 was advertised, expose real formats the device has.
        if (n_sizes == 0) {
            for (AVCaptureDeviceFormat *fmt in dev.formats) {
                if (n_sizes >= sizes_cap) break;
                CMVideoDimensions d = CMVideoFormatDescriptionGetDimensions(fmt.formatDescription);
                if (d.width < 16 || d.height < 16 || (d.width & 1) || (d.height & 1)) continue;
                int dup = 0;
                for (int j = 0; j < n_sizes; j++) {
                    if (sizes_wh[j * 2] == (uint32_t)d.width && sizes_wh[j * 2 + 1] == (uint32_t)d.height) { dup = 1; break; }
                }
                if (!dup) {
                    sizes_wh[n_sizes * 2] = (uint32_t)d.width;
                    sizes_wh[n_sizes * 2 + 1] = (uint32_t)d.height;
                    n_sizes++;
                }
            }
        }
        if (max_fps) *max_fps = (best_fps > 30) ? 30 : best_fps;
        return n_sizes;
    }
}

@interface TDCamDelegate : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate> {
@public
    pthread_mutex_t lock;
    uint8_t *buf;
    size_t cap;
    size_t len;
    uint32_t w;
    uint32_t h;
    int64_t pts_ns;
    uint64_t seq;
    int disconnected;
    AVCaptureDevice *device;
    id disc_obs;
}
@end

@implementation TDCamDelegate
- (instancetype)init {
    self = [super init];
    if (self) {
        pthread_mutex_init(&lock, NULL);
        buf = NULL;
        cap = 0;
        len = 0;
        w = 0;
        h = 0;
        pts_ns = 0;
        seq = 0;
        disconnected = 0;
    }
    return self;
}

- (void)dealloc {
    if (disc_obs) {
        [[NSNotificationCenter defaultCenter] removeObserver:disc_obs];
        disc_obs = nil;
    }
    free(buf);
    buf = NULL;
    pthread_mutex_destroy(&lock);
}

- (void)captureOutput:(AVCaptureOutput *)output
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
       fromConnection:(AVCaptureConnection *)connection {
    (void)output;
    (void)connection;
    CVImageBufferRef img = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!img) return;
    if (CVPixelBufferLockBaseAddress(img, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) return;

    size_t pw = CVPixelBufferGetWidth(img) & ~(size_t)1;
    size_t ph = CVPixelBufferGetHeight(img) & ~(size_t)1;
    size_t need = pw * ph * 3 / 2;
    if (pw >= 16 && ph >= 16 && CVPixelBufferGetPlaneCount(img) >= 2) {
        const uint8_t *y_src = CVPixelBufferGetBaseAddressOfPlane(img, 0);
        size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(img, 0);
        const uint8_t *uv_src = CVPixelBufferGetBaseAddressOfPlane(img, 1);
        size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(img, 1);
        CMTime t = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
        int64_t pts = CMTIME_IS_VALID(t) ? (int64_t)(CMTimeGetSeconds(t) * 1e9) : 0;

        // Avoid blocking capture thread if consumer is momentarily reading the slot.
        if (pthread_mutex_trylock(&lock) == 0) {
            if (cap < need) {
                uint8_t *nb = realloc(buf, need);
                if (nb) { buf = nb; cap = need; }
            }
            if (buf && cap >= need && y_src && uv_src) {
                size_t y_len = pw * ph;
                for (size_t r = 0; r < ph; r++) {
                    memcpy(buf + r * pw, y_src + r * y_stride, pw);
                }
                for (size_t r = 0; r < ph / 2; r++) {
                    const uint8_t *s = uv_src + r * uv_stride;
                    uint8_t *d = buf + y_len + r * pw;
                    // NV12 (U, V) -> NV21 (V, U)
                    for (size_t c = 0; c < pw; c += 2) {
                        d[c] = s[c + 1];
                        d[c + 1] = s[c];
                    }
                }
                len = need;
                w = (uint32_t)pw;
                h = (uint32_t)ph;
                pts_ns = pts;
                seq++;
            }
            pthread_mutex_unlock(&lock);
        }
    }
    CVPixelBufferUnlockBaseAddress(img, kCVPixelBufferLock_ReadOnly);
}
@end

typedef struct {
    AVCaptureSession *session;
    AVCaptureDevice *device;
    TDCamDelegate *delegate;
    dispatch_queue_t queue;
} TDCamHandle;

static int ensure_permission(char *err_buf, int err_cap) {
    AVAuthorizationStatus st = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
    if (st == AVAuthorizationStatusAuthorized) return 1;
    if (st == AVAuthorizationStatusDenied || st == AVAuthorizationStatusRestricted) {
        set_err(err_buf, err_cap, "camera permission denied");
        return 0;
    }
    __block BOOL granted = NO;
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL ok) {
        granted = ok;
        dispatch_semaphore_signal(sem);
    }];
    dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC));
    if (!granted) set_err(err_buf, err_cap, "camera permission denied");
    return granted ? 1 : 0;
}

void *td_cam_open(
    int32_t index,
    uint32_t req_w, uint32_t req_h, uint32_t req_fps,
    uint32_t *out_w, uint32_t *out_h, uint32_t *out_fps,
    char *err_buf, int32_t err_cap
) {
    @autoreleasepool {
        if (!ensure_permission(err_buf, err_cap)) return NULL;
        NSArray<AVCaptureDevice *> *devs = td_devices();
        if (index < 0 || (NSUInteger)index >= [devs count]) {
            set_err(err_buf, err_cap, "camera unavailable");
            return NULL;
        }
        AVCaptureDevice *dev = devs[(NSUInteger)index];
        NSError *error = nil;
        AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:dev error:&error];
        if (!input || error) {
            set_err(err_buf, err_cap, error ? [[error localizedDescription] UTF8String] : "camera busy or unavailable");
            return NULL;
        }

        // Select the closest real format matching the requested size.
        AVCaptureDeviceFormat *best_fmt = nil;
        CMVideoDimensions best_dim = {0, 0};
        int64_t best_diff = INT64_MAX;
        uint32_t target_fps = (req_fps > 0 && req_fps <= 30) ? req_fps : 30;
        for (AVCaptureDeviceFormat *fmt in dev.formats) {
            CMVideoDimensions d = CMVideoFormatDescriptionGetDimensions(fmt.formatDescription);
            if (d.width < 16 || d.height < 16 || (d.width & 1) || (d.height & 1)) continue;
            int64_t diff = llabs((int64_t)d.width - (int64_t)req_w) + llabs((int64_t)d.height - (int64_t)req_h);
            if (diff < best_diff) {
                best_diff = diff;
                best_fmt = fmt;
                best_dim = d;
            }
        }
        AVCaptureSession *session = [[AVCaptureSession alloc] init];
        [session beginConfiguration];
        if (best_dim.width == 640 && best_dim.height == 480 && [session canSetSessionPreset:AVCaptureSessionPreset640x480]) {
            session.sessionPreset = AVCaptureSessionPreset640x480;
        } else if (best_dim.width == 1280 && best_dim.height == 720 && [session canSetSessionPreset:AVCaptureSessionPreset1280x720]) {
            session.sessionPreset = AVCaptureSessionPreset1280x720;
        }
        if (![session canAddInput:input]) {
            [session commitConfiguration];
            set_err(err_buf, err_cap, "cannot attach camera input");
            return NULL;
        }
        [session addInput:input];

        AVCaptureVideoDataOutput *output = [[AVCaptureVideoDataOutput alloc] init];
        output.alwaysDiscardsLateVideoFrames = YES;
        uint32_t target_w = (best_dim.width > 0) ? (uint32_t)best_dim.width : req_w;
        uint32_t target_h = (best_dim.height > 0) ? (uint32_t)best_dim.height : req_h;
        output.videoSettings = @{
            (id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (id)kCVPixelBufferWidthKey: @(target_w),
            (id)kCVPixelBufferHeightKey: @(target_h),
        };
        if (![session canAddOutput:output]) {
            [session commitConfiguration];
            set_err(err_buf, err_cap, "cannot attach camera output");
            return NULL;
        }
        [session addOutput:output];
        [session commitConfiguration];

        // Re-apply activeFormat and frame duration after commitConfiguration so the preset does not override them.
        if (best_fmt && [dev lockForConfiguration:&error]) {
            dev.activeFormat = best_fmt;
            for (AVFrameRateRange *r in best_fmt.videoSupportedFrameRateRanges) {
                if ((double)target_fps >= r.minFrameRate && (double)target_fps <= r.maxFrameRate) {
                    CMTime dur = CMTimeMake(1, (int32_t)target_fps);
                    dev.activeVideoMinFrameDuration = dur;
                    dev.activeVideoMaxFrameDuration = dur;
                    break;
                }
            }
            [dev unlockForConfiguration];
        }

        TDCamDelegate *del = [[TDCamDelegate alloc] init];
        del->device = dev;
        __weak TDCamDelegate *weak_del = del;
        del->disc_obs = [[NSNotificationCenter defaultCenter]
            addObserverForName:AVCaptureDeviceWasDisconnectedNotification
                        object:dev
                         queue:nil
                    usingBlock:^(NSNotification *note) {
                        (void)note;
                        TDCamDelegate *strong = weak_del;
                        if (strong) {
                            pthread_mutex_lock(&strong->lock);
                            strong->disconnected = 1;
                            pthread_mutex_unlock(&strong->lock);
                        }
                    }];
        dispatch_queue_t q = dispatch_queue_create("com.tinydroid.camera", DISPATCH_QUEUE_SERIAL);
        [output setSampleBufferDelegate:del queue:q];

        TDCamHandle *h = calloc(1, sizeof(TDCamHandle));
        if (!h) {
            set_err(err_buf, err_cap, "out of memory");
            return NULL;
        }
        h->session = session;
        h->device = dev;
        h->delegate = del;
        h->queue = q;

        if (out_w) *out_w = (best_dim.width > 0) ? (uint32_t)best_dim.width : req_w;
        if (out_h) *out_h = (best_dim.height > 0) ? (uint32_t)best_dim.height : req_h;
        if (out_fps) *out_fps = target_fps;
        return h;
    }
}

int32_t td_cam_start(void *ptr, char *err_buf, int32_t err_cap) {
    if (!ptr) { set_err(err_buf, err_cap, "camera closed"); return -1; }
    @autoreleasepool {
        TDCamHandle *h = (TDCamHandle *)ptr;
        if (![h->session isRunning]) [h->session startRunning];
        if (![h->session isRunning]) {
            set_err(err_buf, err_cap, "camera failed to start");
            return -1;
        }
        return 0;
    }
}

int32_t td_cam_pull(
    void *ptr, uint64_t *seq,
    uint8_t *dst, size_t dst_cap,
    uint32_t *out_w, uint32_t *out_h, int64_t *out_pts_ns,
    size_t *out_len, char *err_buf, int32_t err_cap
) {
    if (!ptr) { set_err(err_buf, err_cap, "camera closed"); return -1; }
    TDCamHandle *h = (TDCamHandle *)ptr;
    TDCamDelegate *del = h->delegate;
    if (pthread_mutex_trylock(&del->lock) != 0) return 0;
    if (del->disconnected) {
        pthread_mutex_unlock(&del->lock);
        set_err(err_buf, err_cap, "device disconnected");
        return -1;
    }
    if (!del->buf || del->len == 0 || (seq && del->seq == *seq)) {
        pthread_mutex_unlock(&del->lock);
        return 0;
    }
    if (dst_cap < del->len) {
        if (out_len) *out_len = del->len;
        pthread_mutex_unlock(&del->lock);
        return 2;
    }
    memcpy(dst, del->buf, del->len);
    if (out_w) *out_w = del->w;
    if (out_h) *out_h = del->h;
    if (out_pts_ns) *out_pts_ns = del->pts_ns;
    if (out_len) *out_len = del->len;
    if (seq) *seq = del->seq;
    pthread_mutex_unlock(&del->lock);
    return 1;
}

void td_cam_stop(void *ptr) {
    if (!ptr) return;
    @autoreleasepool {
        TDCamHandle *h = (TDCamHandle *)ptr;
        if ([h->session isRunning]) [h->session stopRunning];
    }
}

void td_cam_close(void *ptr) {
    if (!ptr) return;
    @autoreleasepool {
        TDCamHandle *h = (TDCamHandle *)ptr;
        if ([h->session isRunning]) [h->session stopRunning];
        for (AVCaptureOutput *o in h->session.outputs) {
            if ([o isKindOfClass:[AVCaptureVideoDataOutput class]]) {
                [(AVCaptureVideoDataOutput *)o setSampleBufferDelegate:nil queue:NULL];
            }
        }
        h->session = nil;
        h->device = nil;
        h->delegate = nil;
        h->queue = NULL;
        free(h);
    }
}
