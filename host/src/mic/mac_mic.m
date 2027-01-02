// AVFoundation microphone capture bridge for macOS (Intel x86_64 and Apple Silicon arm64).
// Uses ARC, zero external dependencies, fixed ring buffer reuse, frame-aligned overflow,
// linear resampling when hardware rate differs from requested rate, and non-blocking pulls.
#import <AVFoundation/AVFoundation.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreMedia/CoreMedia.h>
#import <Foundation/Foundation.h>
#include <math.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define TD_MIC_RING_CAP (48000 * 2 * 2)

static void set_mic_err(char *buf, int cap, const char *msg) {
    if (!buf || cap <= 0) return;
    snprintf(buf, (size_t)cap, "%s", msg ? msg : "microphone error");
}

static int16_t f32_to_i16(float v) {
    if (v >= 1.0f) return 32767;
    if (v <= -1.0f) return -32768;
    return (int16_t)(v * 32767.0f);
}

@interface TDMicDelegate : NSObject <AVCaptureAudioDataOutputSampleBufferDelegate> {
@public
    pthread_mutex_t lock;
    int16_t *ring;
    size_t cap;
    size_t head;
    size_t count;
    uint32_t target_rate;
    uint32_t target_ch;
    int disconnected;
    int logged_fmt;
    int skip_frames;
    double rs_pos;
    int16_t prev_l;
    int16_t prev_r;
    int has_prev;
    uint64_t cb_count;
    uint64_t frames_in;
    uint64_t frames_out;
    uint64_t dropped_frames;
    id disc_obs;
}
@end

@implementation TDMicDelegate
- (instancetype)initWithRate:(uint32_t)rate channels:(uint32_t)ch {
    self = [super init];
    if (self) {
        pthread_mutex_init(&lock, NULL);
        target_rate = (rate >= 8000 && rate <= 96000) ? rate : 48000;
        target_ch = (ch == 2) ? 2 : 1;
        // Keep ring capacity divisible by target_ch so frames never split on wrap.
        cap = (TD_MIC_RING_CAP / target_ch) * target_ch;
        ring = calloc(cap, sizeof(int16_t));
        head = 0;
        count = 0;
        disconnected = 0;
        logged_fmt = 0;
        rs_pos = 0.0;
        skip_frames = 0;
        prev_l = 0;
        prev_r = 0;
        has_prev = 0;
        cb_count = 0;
        frames_in = 0;
        frames_out = 0;
        dropped_frames = 0;
    }
    return self;
}

- (void)dealloc {
    if (disc_obs) {
        [[NSNotificationCenter defaultCenter] removeObserver:disc_obs];
        disc_obs = nil;
    }
    free(ring);
    ring = NULL;
    pthread_mutex_destroy(&lock);
}

- (void)pushFrameL:(int16_t)l R:(int16_t)r {
    if (!ring || cap < target_ch) return;
    if (count + target_ch > cap) {
        head = (head + target_ch) % cap;
        count -= target_ch;
        dropped_frames++;
    }
    if (target_ch == 1) {
        ring[(head + count) % cap] = l;
        count += 1;
    } else {
        ring[(head + count) % cap] = l;
        ring[(head + count + 1) % cap] = r;
        count += 2;
    }
    frames_out++;
}

- (void)emitFrameL:(int16_t)l R:(int16_t)r srcRate:(double)srcRate {
    frames_in++;
    if (srcRate <= 0.0 || fabs(srcRate - (double)target_rate) < 1.0) {
        [self pushFrameL:l R:r];
        prev_l = l;
        prev_r = r;
        has_prev = 1;
        return;
    }
    if (!has_prev) {
        prev_l = l;
        prev_r = r;
        has_prev = 1;
        rs_pos = 0.0;
        [self pushFrameL:l R:r];
        return;
    }
    double step = srcRate / (double)target_rate;
    while (rs_pos < 1.0) {
        double t = rs_pos;
        int16_t ol = (int16_t)((double)prev_l + ((double)l - (double)prev_l) * t);
        int16_t orr = (int16_t)((double)prev_r + ((double)r - (double)prev_r) * t);
        [self pushFrameL:ol R:orr];
        rs_pos += step;
    }
    rs_pos -= 1.0;
    prev_l = l;
    prev_r = r;
}

- (void)captureOutput:(AVCaptureOutput *)output
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
       fromConnection:(AVCaptureConnection *)connection {
    (void)output;
    (void)connection;
    CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
    const AudioStreamBasicDescription *asbd = fmt ? CMAudioFormatDescriptionGetStreamBasicDescription(fmt) : NULL;
    if (!asbd || asbd->mFormatID != kAudioFormatLinearPCM || asbd->mChannelsPerFrame == 0) return;

    size_t list_size = 0;
    OSStatus st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer, &list_size, NULL, 0, NULL, NULL, 0, NULL
    );
    if (st != noErr || list_size == 0) return;

    AudioBufferList *list = (AudioBufferList *)malloc(list_size);
    if (!list) return;
    CMBlockBufferRef block = NULL;
    st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer, NULL, list, list_size, NULL, NULL, 0, &block
    );
    if (st != noErr) {
        free(list);
        if (block) CFRelease(block);
        return;
    }

    int is_float = (asbd->mFormatFlags & kAudioFormatFlagIsFloat) != 0;
    int is_non_interleaved = (asbd->mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0;
    uint32_t src_ch = asbd->mChannelsPerFrame;
    uint32_t bits = asbd->mBitsPerChannel;
    if (!((is_float && bits == 32) || (!is_float && bits == 16))) {
        free(list);
        if (block) CFRelease(block);
        return;
    }

    if (pthread_mutex_trylock(&lock) == 0) {
        cb_count++;
        if (!logged_fmt) {
            logged_fmt = 1;
            // Metadata only (no audio samples logged).
            fprintf(stderr, "mic: actual rate=%.0f req=%u ch=%u target_ch=%u bits=%u bpf=%u flags=0x%x ni=%d nbufs=%u\n",
                asbd->mSampleRate, target_rate, src_ch, target_ch, bits,
                asbd->mBytesPerFrame, asbd->mFormatFlags, is_non_interleaved, list->mNumberBuffers);
        }
        if (!is_non_interleaved && list->mNumberBuffers >= 1 && list->mBuffers[0].mData) {
            uint32_t bytes_per_frame = asbd->mBytesPerFrame ? asbd->mBytesPerFrame : (bits / 8) * src_ch;
            size_t frames = bytes_per_frame ? list->mBuffers[0].mDataByteSize / bytes_per_frame : 0;
            const uint8_t *raw = (const uint8_t *)list->mBuffers[0].mData;
            for (size_t i = 0; i < frames; i++) {
                if (skip_frames > 0) { skip_frames--; continue; }
                const uint8_t *fp = raw + i * bytes_per_frame;
                int16_t l = 0, r = 0;
                if (is_float && bits == 32) {
                    float fl = 0.0f, fr = 0.0f;
                    memcpy(&fl, fp, 4);
                    if (src_ch >= 2) memcpy(&fr, fp + 4, 4); else fr = fl;
                    l = f32_to_i16(fl); r = f32_to_i16(fr);
                } else {
                    memcpy(&l, fp, 2);
                    if (src_ch >= 2) memcpy(&r, fp + 2, 2); else r = l;
                }
                if (target_ch == 1 && src_ch >= 2) {
                    l = (int16_t)(((int32_t)l + (int32_t)r) / 2);
                    r = l;
                }
                [self emitFrameL:l R:r srcRate:asbd->mSampleRate];
            }
        } else if (is_non_interleaved && list->mNumberBuffers >= 1 && list->mBuffers[0].mData) {
            uint32_t sample_bytes = bits / 8;
            size_t frames = sample_bytes ? list->mBuffers[0].mDataByteSize / sample_bytes : 0;
            int has_b1 = (list->mNumberBuffers >= 2 && list->mBuffers[1].mData != NULL);
            if (has_b1 && sample_bytes) {
                size_t f1 = list->mBuffers[1].mDataByteSize / sample_bytes;
                if (f1 < frames) frames = f1;
            }
            const uint8_t *b0 = (const uint8_t *)list->mBuffers[0].mData;
            const uint8_t *b1 = has_b1 ? (const uint8_t *)list->mBuffers[1].mData : b0;
            for (size_t i = 0; i < frames; i++) {
                if (skip_frames > 0) { skip_frames--; continue; }
                int16_t l = 0, r = 0;
                if (is_float && bits == 32) {
                    float fl = 0.0f, fr = 0.0f;
                    memcpy(&fl, b0 + i * 4, 4);
                    memcpy(&fr, b1 + i * 4, 4);
                    l = f32_to_i16(fl); r = f32_to_i16(fr);
                } else {
                    memcpy(&l, b0 + i * 2, 2);
                    memcpy(&r, b1 + i * 2, 2);
                }
                if (target_ch == 1 && has_b1) {
                    l = (int16_t)(((int32_t)l + (int32_t)r) / 2);
                    r = l;
                }
                [self emitFrameL:l R:r srcRate:asbd->mSampleRate];
            }
        }
        pthread_mutex_unlock(&lock);
    }
    free(list);
    if (block) CFRelease(block);
}
@end

typedef struct {
    AVCaptureSession *session;
    AVCaptureDevice *device;
    TDMicDelegate *delegate;
    dispatch_queue_t queue;
} TDMicHandle;

static int ensure_mic_permission(char *err_buf, int err_cap) {
    AVAuthorizationStatus st = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
    if (st == AVAuthorizationStatusAuthorized) return 1;
    if (st == AVAuthorizationStatusDenied || st == AVAuthorizationStatusRestricted) {
        set_mic_err(err_buf, err_cap, "microphone permission denied");
        return 0;
    }
    __block BOOL granted = NO;
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL ok) {
        granted = ok;
        dispatch_semaphore_signal(sem);
    }];
    dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC));
    if (!granted) set_mic_err(err_buf, err_cap, "microphone permission denied");
    return granted ? 1 : 0;
}

void *td_mic_open(
    uint32_t req_rate, uint32_t req_ch,
    uint32_t *out_rate, uint32_t *out_ch,
    char *err_buf, int32_t err_cap
) {
    @autoreleasepool {
        if (!ensure_mic_permission(err_buf, err_cap)) return NULL;
        AVCaptureDevice *dev = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeAudio];
        if (!dev) {
            set_mic_err(err_buf, err_cap, "microphone unavailable");
            return NULL;
        }
        NSError *error = nil;
        AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:dev error:&error];
        if (!input || error) {
            set_mic_err(err_buf, err_cap, error ? [[error localizedDescription] UTF8String] : "microphone busy or unavailable");
            return NULL;
        }

        uint32_t rate = (req_rate >= 8000 && req_rate <= 96000) ? req_rate : 48000;
        uint32_t ch = (req_ch == 2) ? 2 : 1;

        AVCaptureSession *session = [[AVCaptureSession alloc] init];
        [session beginConfiguration];
        if (![session canAddInput:input]) {
            [session commitConfiguration];
            set_mic_err(err_buf, err_cap, "cannot attach microphone input");
            return NULL;
        }
        [session addInput:input];

        AVCaptureAudioDataOutput *output = [[AVCaptureAudioDataOutput alloc] init];
        output.audioSettings = @{
            AVFormatIDKey: @(kAudioFormatLinearPCM),
            AVSampleRateKey: @(rate),
            AVNumberOfChannelsKey: @(ch),
            AVLinearPCMBitDepthKey: @16,
            AVLinearPCMIsFloatKey: @NO,
            AVLinearPCMIsBigEndianKey: @NO,
            AVLinearPCMIsNonInterleaved: @NO,
        };
        if (![session canAddOutput:output]) {
            [session commitConfiguration];
            set_mic_err(err_buf, err_cap, "cannot attach microphone output");
            return NULL;
        }
        [session addOutput:output];
        [session commitConfiguration];

        TDMicDelegate *del = [[TDMicDelegate alloc] initWithRate:rate channels:ch];
        __weak TDMicDelegate *weak_del = del;
        del->disc_obs = [[NSNotificationCenter defaultCenter]
            addObserverForName:AVCaptureDeviceWasDisconnectedNotification
                        object:dev
                         queue:nil
                    usingBlock:^(NSNotification *note) {
                        (void)note;
                        TDMicDelegate *strong = weak_del;
                        if (strong) {
                            pthread_mutex_lock(&strong->lock);
                            strong->disconnected = 1;
                            pthread_mutex_unlock(&strong->lock);
                        }
                    }];
        dispatch_queue_t q = dispatch_queue_create("com.tinydroid.mic", DISPATCH_QUEUE_SERIAL);
        [output setSampleBufferDelegate:del queue:q];

        TDMicHandle *h = calloc(1, sizeof(TDMicHandle));
        if (!h) {
            set_mic_err(err_buf, err_cap, "out of memory");
            return NULL;
        }
        h->session = session;
        h->device = dev;
        h->delegate = del;
        h->queue = q;
        if (out_rate) *out_rate = rate;
        if (out_ch) *out_ch = ch;
        return h;
    }
}

int32_t td_mic_start(void *ptr, char *err_buf, int32_t err_cap) {
    if (!ptr) { set_mic_err(err_buf, err_cap, "microphone closed"); return -1; }
    @autoreleasepool {
        TDMicHandle *h = (TDMicHandle *)ptr;
        TDMicDelegate *del = h->delegate;
        pthread_mutex_lock(&del->lock);
        del->head = 0;
        del->count = 0;
        del->rs_pos = 0.0;
        del->has_prev = 0;
        del->logged_fmt = 0;
        del->cb_count = 0;
        /* Drop the mic's power-up transient (first ~40 ms can saturate on a cold start). */
        del->skip_frames = (int)(del->target_rate / 25);
        del->frames_in = 0;
        del->frames_out = 0;
        del->dropped_frames = 0;
        pthread_mutex_unlock(&del->lock);
        if (![h->session isRunning]) [h->session startRunning];
        if (![h->session isRunning]) {
            set_mic_err(err_buf, err_cap, "microphone failed to start");
            return -1;
        }
        return 0;
    }
}

ptrdiff_t td_mic_pull(void *ptr, int16_t *dst, size_t cap_samples, char *err_buf, int32_t err_cap) {
    if (!ptr) { set_mic_err(err_buf, err_cap, "microphone closed"); return -1; }
    TDMicHandle *h = (TDMicHandle *)ptr;
    TDMicDelegate *del = h->delegate;
    if (pthread_mutex_trylock(&del->lock) != 0) return 0;
    if (del->disconnected) {
        pthread_mutex_unlock(&del->lock);
        set_mic_err(err_buf, err_cap, "microphone disconnected");
        return -1;
    }
    size_t n = del->count < cap_samples ? del->count : cap_samples;
    // Always pull whole frames so stereo L/R stays aligned.
    n = (n / del->target_ch) * del->target_ch;
    for (size_t i = 0; i < n; i++) {
        dst[i] = del->ring[del->head];
        del->head = (del->head + 1) % del->cap;
    }
    del->count -= n;
    pthread_mutex_unlock(&del->lock);
    return (ptrdiff_t)n;
}

void td_mic_stop(void *ptr) {
    if (!ptr) return;
    @autoreleasepool {
        TDMicHandle *h = (TDMicHandle *)ptr;
        if ([h->session isRunning]) [h->session stopRunning];
        TDMicDelegate *del = h->delegate;
        pthread_mutex_lock(&del->lock);
        fprintf(stderr, "mic: stop callbacks=%llu frames_in=%llu frames_out=%llu dropped=%llu\n",
            (unsigned long long)del->cb_count, (unsigned long long)del->frames_in,
            (unsigned long long)del->frames_out, (unsigned long long)del->dropped_frames);
        pthread_mutex_unlock(&del->lock);
    }
}

void td_mic_close(void *ptr) {
    if (!ptr) return;
    @autoreleasepool {
        TDMicHandle *h = (TDMicHandle *)ptr;
        if ([h->session isRunning]) [h->session stopRunning];
        for (AVCaptureOutput *o in h->session.outputs) {
            if ([o isKindOfClass:[AVCaptureAudioDataOutput class]]) {
                [(AVCaptureAudioDataOutput *)o setSampleBufferDelegate:nil queue:NULL];
            }
        }
        h->session = nil;
        h->device = nil;
        h->delegate = nil;
        h->queue = NULL;
        free(h);
    }
}
