#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#import <VideoToolbox/VideoToolbox.h>
#include <pthread.h>

@interface TDMovie : NSObject {
@public
    AVAssetWriter *writer;
    AVAssetWriterInput *video, *audio;
    AVAssetWriterInputPixelBufferAdaptor *pixels;
    CMAudioFormatDescriptionRef format;
    int rate, channels;
    BOOL hasVideo, hasAudio;
}
@end

@implementation TDMovie
- (void)dealloc { if (format) CFRelease(format); }
@end

void *td_movie_open(const char *path, int w, int h, int fps, int rotation, int bitrate, int rate, int channels, int audioRate) {
    @autoreleasepool {
        TDMovie *m = [TDMovie new];
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
        m->writer = [[AVAssetWriter alloc] initWithURL:url fileType:(w ? AVFileTypeMPEG4 : AVFileTypeAppleM4A) error:NULL];
        if (w) {
            NSDictionary *settings = @{AVVideoCodecKey:AVVideoCodecTypeH264, AVVideoWidthKey:@(w), AVVideoHeightKey:@(h),
                AVVideoCompressionPropertiesKey:@{AVVideoAverageBitRateKey:@(bitrate), AVVideoExpectedSourceFrameRateKey:@(fps)}};
            m->video = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo outputSettings:settings];
            m->video.expectsMediaDataInRealTime = YES;
            m->video.transform = CGAffineTransformMakeRotation(rotation * M_PI / 180);
            NSDictionary *attrs = @{(id)kCVPixelBufferPixelFormatTypeKey:@(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
                (id)kCVPixelBufferWidthKey:@(w), (id)kCVPixelBufferHeightKey:@(h), (id)kCVPixelBufferIOSurfacePropertiesKey:@{}};
            m->pixels = [AVAssetWriterInputPixelBufferAdaptor assetWriterInputPixelBufferAdaptorWithAssetWriterInput:m->video sourcePixelBufferAttributes:attrs];
            if (![m->writer canAddInput:m->video]) return NULL;
            [m->writer addInput:m->video];
        }
        if (rate) {
            m->rate = rate;
            m->channels = channels;
            AudioStreamBasicDescription asbd = {rate, kAudioFormatLinearPCM, kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
                2u*channels, 1, 2u*channels, channels, 16, 0};
            if (CMAudioFormatDescriptionCreate(NULL, &asbd, 0, NULL, 0, NULL, NULL, &m->format)) return NULL;
            NSDictionary *aac = @{AVFormatIDKey:@(kAudioFormatMPEG4AAC), AVSampleRateKey:@(rate), AVNumberOfChannelsKey:@(channels), AVEncoderBitRateKey:@(audioRate)};
            m->audio = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeAudio outputSettings:aac sourceFormatHint:m->format];
            m->audio.expectsMediaDataInRealTime = YES;
            if (![m->writer canAddInput:m->audio]) return NULL;
            [m->writer addInput:m->audio];
        }
        if (![m->writer startWriting]) { NSLog(@"Media writer failed to start (%ld)", (long)m->writer.error.code); return NULL; }
        [m->writer startSessionAtSourceTime:kCMTimeZero];
        return (__bridge_retained void *)m;
    }
}

int td_movie_video(void *ctx, const uint8_t *src, size_t w, size_t h, int64_t ns) {
    @autoreleasepool {
        TDMovie *m = (__bridge TDMovie *)ctx;
        if (m->writer.status != AVAssetWriterStatusWriting) return 0;
        if (!m->video.readyForMoreMediaData) return 1;
        CVPixelBufferRef p;
        CVPixelBufferPoolRef pool = m->pixels.pixelBufferPool;
        if (!pool || CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &p)) return 0;
        if (CVPixelBufferLockBaseAddress(p, 0)) { CVPixelBufferRelease(p); return 0; }
        for (int plane = 0; plane < 2; plane++) {
            uint8_t *dst = CVPixelBufferGetBaseAddressOfPlane(p, plane);
            size_t stride = CVPixelBufferGetBytesPerRowOfPlane(p, plane);
            for (size_t y = 0; y < (h >> plane); y++, dst += stride, src += w) {
                if (!plane) memcpy(dst, src, w);
                else for (size_t x = 0; x < w; x += 2) { dst[x] = src[x+1]; dst[x+1] = src[x]; }
            }
        }
        CVPixelBufferUnlockBaseAddress(p, 0);
        BOOL ok = [m->pixels appendPixelBuffer:p withPresentationTime:CMTimeMake(ns, 1000000000)];
        CVPixelBufferRelease(p);
        if (ok) m->hasVideo = YES;
        return ok;
    }
}

int td_movie_audio(void *ctx, const int16_t *pcm, size_t count, int64_t ns) {
    @autoreleasepool {
        TDMovie *m = (__bridge TDMovie *)ctx;
        if (!m->audio || m->writer.status != AVAssetWriterStatusWriting) return 0;
        if (!m->audio.readyForMoreMediaData) return -1;
        CMBlockBufferRef block;
        size_t bytes = count * sizeof(*pcm);
        if (CMBlockBufferCreateWithMemoryBlock(NULL, NULL, bytes, NULL, NULL, 0, bytes, 0, &block)) return 0;
        CMSampleBufferRef sample = NULL;
        CMSampleTimingInfo timing = {CMTimeMake(1, m->rate), CMTimeMake(ns, 1000000000), kCMTimeInvalid};
        size_t size = 2 * m->channels;
        BOOL ok = !CMBlockBufferReplaceDataBytes(pcm, block, 0, bytes) &&
            !CMSampleBufferCreateReady(NULL, block, m->format, bytes/size, 1, &timing, 1, &size, &sample) &&
            [m->audio appendSampleBuffer:sample];
        if (sample) CFRelease(sample);
        CFRelease(block);
        if (ok) m->hasAudio = YES;
        return ok;
    }
}

int td_movie_close(void *ctx, int finish) {
    @autoreleasepool {
        TDMovie *m = (__bridge_transfer TDMovie *)ctx;
        if (m->writer.status != AVAssetWriterStatusWriting) return 0;
        if (!finish || (m->video && !m->hasVideo) || (m->audio && !m->hasAudio)) { [m->writer cancelWriting]; return 0; }
        [m->video markAsFinished];
        [m->audio markAsFinished];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [m->writer finishWritingWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
        return m->writer.status == AVAssetWriterStatusCompleted;
    }
}

// ---- VideoToolbox H.264 encoder for MediaCodec input Surface ----

@interface TDVencPacket : NSObject {
@public
    NSData *data;
    int64_t ptsUs;
    BOOL key;
}
@end
@implementation TDVencPacket
@end

@interface TDVideoEncoder : NSObject {
@public
    VTCompressionSessionRef session;
    int w, h;
    pthread_mutex_t lock;
    NSData *sps, *pps;
    NSMutableArray<TDVencPacket *> *packets;
    int64_t lastPtsUs;
    BOOL hasPts;
    BOOL failed;
}
@end
@implementation TDVideoEncoder
- (void)dealloc {
    pthread_mutex_destroy(&lock);
}
@end

static void td_venc_append_nal(NSMutableData *out, const uint8_t *bytes, size_t len) {
    static const uint8_t sc[4] = {0, 0, 0, 1};
    [out appendBytes:sc length:4];
    [out appendBytes:bytes length:len];
}

static void td_venc_callback(void *ref, void *sourceRef, OSStatus status, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
    (void)sourceRef;
    (void)flags;
    @autoreleasepool {
        TDVideoEncoder *e = (__bridge TDVideoEncoder *)ref;
        if (!e) return;
        if (status != noErr || !sample || !CMSampleBufferDataIsReady(sample)) {
            pthread_mutex_lock(&e->lock);
            e->failed = YES;
            pthread_mutex_unlock(&e->lock);
            return;
        }
        BOOL key = YES;
        CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, NO);
        if (attachments && CFArrayGetCount(attachments) > 0) {
            CFDictionaryRef dict = CFArrayGetValueAtIndex(attachments, 0);
            if (dict && CFDictionaryContainsKey(dict, kCMSampleAttachmentKey_NotSync)) {
                key = !CFBooleanGetValue(CFDictionaryGetValue(dict, kCMSampleAttachmentKey_NotSync));
            }
        }
        NSData *newSps = nil, *newPps = nil;
        if (key) {
            CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sample);
            if (fmt) {
                const uint8_t *sp = NULL, *pp = NULL;
                size_t sl = 0, pl = 0;
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, 0, &sp, &sl, NULL, NULL) == noErr && sp && sl > 0) {
                    NSMutableData *d = [NSMutableData dataWithCapacity:sl + 4];
                    td_venc_append_nal(d, sp, sl);
                    newSps = d;
                }
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, 1, &pp, &pl, NULL, NULL) == noErr && pp && pl > 0) {
                    NSMutableData *d = [NSMutableData dataWithCapacity:pl + 4];
                    td_venc_append_nal(d, pp, pl);
                    newPps = d;
                }
            }
        }
        CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
        if (!block) return;
        size_t total = 0;
        char *raw = NULL;
        if (CMBlockBufferGetDataPointer(block, 0, NULL, &total, &raw) != noErr || !raw || total < 4) return;
        NSMutableData *annex = [NSMutableData dataWithCapacity:total + 16];
        size_t pos = 0;
        while (pos + 4 <= total) {
            uint32_t nlen = ((uint8_t)raw[pos] << 24) | ((uint8_t)raw[pos + 1] << 16) |
                            ((uint8_t)raw[pos + 2] << 8) | (uint8_t)raw[pos + 3];
            pos += 4;
            if (nlen == 0 || pos + nlen > total) break;
            td_venc_append_nal(annex, (const uint8_t *)raw + pos, nlen);
            pos += nlen;
        }
        if (annex.length == 0) return;
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        int64_t ptsUs = CMTIME_IS_VALID(pts) ? (int64_t)(CMTimeGetSeconds(pts) * 1e6 + 0.5) : 0;
        TDVencPacket *pkt = [TDVencPacket new];
        pkt->data = annex;
        pkt->ptsUs = ptsUs;
        pkt->key = key;
        pthread_mutex_lock(&e->lock);
        if (e->hasPts && ptsUs <= e->lastPtsUs) ptsUs = e->lastPtsUs + 1;
        e->lastPtsUs = ptsUs;
        e->hasPts = YES;
        pkt->ptsUs = ptsUs;
        if (newSps && !e->sps) e->sps = newSps;
        if (newPps && !e->pps) e->pps = newPps;
        [e->packets addObject:pkt];
        pthread_mutex_unlock(&e->lock);
    }
}

void *td_venc_open(int w, int h, int fps, int bitrate, int keyInterval) {
    @autoreleasepool {
        if (w < 16 || h < 16 || (w & 1) || (h & 1)) return NULL;
        TDVideoEncoder *e = [TDVideoEncoder new];
        e->w = w;
        e->h = h;
        pthread_mutex_init(&e->lock, NULL);
        e->packets = [NSMutableArray array];
        int useFps = (fps >= 1 && fps <= 60) ? fps : 30;
        int useBitrate = (bitrate >= 64000) ? bitrate : (w >= 1280 ? 4000000 : 2000000);
        int useGop = useFps * ((keyInterval >= 1 && keyInterval <= 10) ? keyInterval : 1);
        NSDictionary *attrs = @{
            (id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (id)kCVPixelBufferWidthKey: @(w),
            (id)kCVPixelBufferHeightKey: @(h),
        };
        VTCompressionSessionRef session = NULL;
        OSStatus st = VTCompressionSessionCreate(NULL, w, h, kCMVideoCodecType_H264, NULL, (__bridge CFDictionaryRef)attrs, NULL, td_venc_callback, (__bridge void *)e, &session);
        if (st != noErr || !session) return NULL;
        e->session = session;
        VTSessionSetProperty(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Baseline_AutoLevel);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_AverageBitRate, (__bridge CFNumberRef)@(useBitrate));
        VTSessionSetProperty(session, kVTCompressionPropertyKey_ExpectedFrameRate, (__bridge CFNumberRef)@(useFps));
        VTSessionSetProperty(session, kVTCompressionPropertyKey_MaxKeyFrameInterval, (__bridge CFNumberRef)@(useGop));
        if (VTCompressionSessionPrepareToEncodeFrames(session) != noErr) {
            VTCompressionSessionInvalidate(session);
            CFRelease(session);
            e->session = NULL;
            return NULL;
        }
        return (__bridge_retained void *)e;
    }
}

int td_venc_frame(void *ctx, const uint8_t *ySrc, size_t yStride, const uint8_t *uSrc, size_t uStride, const uint8_t *vSrc, size_t vStride, int64_t ptsNs) {
    @autoreleasepool {
        TDVideoEncoder *e = (__bridge TDVideoEncoder *)ctx;
        if (!e || !e->session) return 0;
        pthread_mutex_lock(&e->lock);
        BOOL failed = e->failed;
        pthread_mutex_unlock(&e->lock);
        if (failed) return 0;
        CVPixelBufferRef p = NULL;
        CVPixelBufferPoolRef pool = VTCompressionSessionGetPixelBufferPool(e->session);
        CVReturn r = pool ? CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &p)
                          : CVPixelBufferCreate(NULL, e->w, e->h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, NULL, &p);
        if (r != kCVReturnSuccess || !p) return 0;
        if (CVPixelBufferLockBaseAddress(p, 0) != kCVReturnSuccess) { CVPixelBufferRelease(p); return 0; }
        uint8_t *dy = CVPixelBufferGetBaseAddressOfPlane(p, 0);
        size_t dys = CVPixelBufferGetBytesPerRowOfPlane(p, 0);
        for (int row = 0; row < e->h; row++) {
            memcpy(dy + (size_t)row * dys, ySrc + (size_t)row * yStride, (size_t)e->w);
        }
        uint8_t *duv = CVPixelBufferGetBaseAddressOfPlane(p, 1);
        size_t duvs = CVPixelBufferGetBytesPerRowOfPlane(p, 1);
        int cw = e->w / 2, ch = e->h / 2;
        for (int row = 0; row < ch; row++) {
            uint8_t *d = duv + (size_t)row * duvs;
            const uint8_t *us = uSrc + (size_t)row * uStride;
            const uint8_t *vs = vSrc + (size_t)row * vStride;
            for (int col = 0; col < cw; col++) {
                d[col * 2] = us[col];
                d[col * 2 + 1] = vs[col];
            }
        }
        CVPixelBufferUnlockBaseAddress(p, 0);
        OSStatus st = VTCompressionSessionEncodeFrame(e->session, p, CMTimeMake(ptsNs, 1000000000), kCMTimeInvalid, NULL, NULL, NULL);
        CVPixelBufferRelease(p);
        return st == noErr ? 1 : 0;
    }
}

void td_venc_flush(void *ctx) {
    @autoreleasepool {
        TDVideoEncoder *e = (__bridge TDVideoEncoder *)ctx;
        if (e && e->session) VTCompressionSessionCompleteFrames(e->session, kCMTimeInvalid);
    }
}

int td_venc_csd(void *ctx, int index, uint8_t *out, size_t cap, size_t *need) {
    @autoreleasepool {
        TDVideoEncoder *e = (__bridge TDVideoEncoder *)ctx;
        if (!e) return 0;
        pthread_mutex_lock(&e->lock);
        NSData *d = (index == 0) ? e->sps : (index == 1) ? e->pps : nil;
        if (!d) { pthread_mutex_unlock(&e->lock); return 0; }
        if (need) *need = d.length;
        if (out && cap >= d.length) {
            memcpy(out, d.bytes, d.length);
            pthread_mutex_unlock(&e->lock);
            return 1;
        }
        pthread_mutex_unlock(&e->lock);
        return 2;
    }
}

int td_venc_pop(void *ctx, uint8_t *out, size_t cap, size_t *need, int64_t *ptsUs, int *key) {
    @autoreleasepool {
        TDVideoEncoder *e = (__bridge TDVideoEncoder *)ctx;
        if (!e) return 0;
        pthread_mutex_lock(&e->lock);
        if (e->packets.count == 0) { pthread_mutex_unlock(&e->lock); return 0; }
        TDVencPacket *pkt = e->packets[0];
        if (need) *need = pkt->data.length;
        if (ptsUs) *ptsUs = pkt->ptsUs;
        if (key) *key = pkt->key ? 1 : 0;
        if (out && cap >= pkt->data.length) {
            memcpy(out, pkt->data.bytes, pkt->data.length);
            [e->packets removeObjectAtIndex:0];
            pthread_mutex_unlock(&e->lock);
            return 1;
        }
        pthread_mutex_unlock(&e->lock);
        return 2;
    }
}

void td_venc_close(void *ctx) {
    @autoreleasepool {
        TDVideoEncoder *e = (__bridge_transfer TDVideoEncoder *)ctx;
        if (e && e->session) {
            VTCompressionSessionCompleteFrames(e->session, kCMTimeInvalid);
            VTCompressionSessionInvalidate(e->session);
            CFRelease(e->session);
            e->session = NULL;
        }
    }
}

// ---- AudioToolbox AAC-LC encoder for MediaCodec ----

@interface TDAudioEncoder : NSObject {
@public
    AudioConverterRef conv;
    int rate, channels;
    NSMutableData *fifo;
    NSData *asc;
    NSMutableArray<TDVencPacket *> *packets;
    int64_t basePtsUs;
    int64_t samplesOut;
    BOOL hasBasePts;
    const uint8_t *curPtr;
    size_t curRemain;
}
@end
@implementation TDAudioEncoder
- (void)dealloc {
    if (conv) AudioConverterDispose(conv);
}
@end

static int td_aac_freq_index(int rate) {
    static const int rates[] = {96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350};
    for (int i = 0; i < (int)(sizeof(rates) / sizeof(rates[0])); i++) {
        if (rates[i] == rate) return i;
    }
    return 3; // 48000 fallback
}

static OSStatus td_aenc_input_cb(
    AudioConverterRef conv,
    UInt32 *ioNumberDataPackets,
    AudioBufferList *ioData,
    AudioStreamPacketDescription **outDataPacketDescription,
    void *inUserData
) {
    (void)conv;
    (void)outDataPacketDescription;
    TDAudioEncoder *e = (__bridge TDAudioEncoder *)inUserData;
    size_t bpf = (size_t)e->channels * 2;
    size_t avail = e->curRemain / bpf;
    if (avail == 0) {
        *ioNumberDataPackets = 0;
        ioData->mBuffers[0].mData = NULL;
        ioData->mBuffers[0].mDataByteSize = 0;
        return -1;
    }
    UInt32 take = (*ioNumberDataPackets < (UInt32)avail) ? *ioNumberDataPackets : (UInt32)avail;
    size_t bytes = (size_t)take * bpf;
    ioData->mNumberBuffers = 1;
    ioData->mBuffers[0].mNumberChannels = (UInt32)e->channels;
    ioData->mBuffers[0].mDataByteSize = (UInt32)bytes;
    ioData->mBuffers[0].mData = (void *)e->curPtr;
    e->curPtr += bytes;
    e->curRemain -= bytes;
    *ioNumberDataPackets = take;
    return noErr;
}

static void td_aenc_drain(TDAudioEncoder *e, BOOL padFinal) {
    size_t frameBytes = 1024u * (size_t)e->channels * 2u;
    while (e->fifo.length >= frameBytes || (padFinal && e->fifo.length > 0)) {
        if (e->fifo.length < frameBytes) {
            size_t pad = frameBytes - e->fifo.length;
            [e->fifo increaseLengthBy:pad];
        }
        e->curPtr = (const uint8_t *)e->fifo.bytes;
        e->curRemain = frameBytes;
        uint8_t outBuf[2048];
        AudioBufferList abl = {0};
        abl.mNumberBuffers = 1;
        abl.mBuffers[0].mNumberChannels = (UInt32)e->channels;
        abl.mBuffers[0].mDataByteSize = sizeof(outBuf);
        abl.mBuffers[0].mData = outBuf;
        UInt32 outPkts = 1;
        AudioStreamPacketDescription pd = {0};
        OSStatus st = AudioConverterFillComplexBuffer(e->conv, td_aenc_input_cb, (__bridge void *)e, &outPkts, &abl, &pd);
        [e->fifo replaceBytesInRange:NSMakeRange(0, frameBytes) withBytes:NULL length:0];
        if ((st == noErr || st == -1) && outPkts == 1 && abl.mBuffers[0].mDataByteSize > 0) {
            TDVencPacket *pkt = [TDVencPacket new];
            pkt->data = [NSData dataWithBytes:outBuf + pd.mStartOffset length:(pd.mDataByteSize ? pd.mDataByteSize : abl.mBuffers[0].mDataByteSize)];
            pkt->ptsUs = e->basePtsUs + (e->samplesOut * 1000000LL) / e->rate;
            pkt->key = YES;
            e->samplesOut += 1024;
            [e->packets addObject:pkt];
        } else {
            break;
        }
    }
}

void *td_aenc_open(int rate, int channels, int bitrate) {
    @autoreleasepool {
        if ((rate != 44100 && rate != 48000 && rate != 16000 && rate != 32000) || (channels != 1 && channels != 2)) {
            return NULL;
        }
        TDAudioEncoder *e = [TDAudioEncoder new];
        e->rate = rate;
        e->channels = channels;
        e->fifo = [NSMutableData data];
        e->packets = [NSMutableArray array];
        AudioStreamBasicDescription inFmt = {0};
        inFmt.mSampleRate = rate;
        inFmt.mFormatID = kAudioFormatLinearPCM;
        inFmt.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
        inFmt.mBytesPerPacket = (UInt32)(channels * 2);
        inFmt.mFramesPerPacket = 1;
        inFmt.mBytesPerFrame = (UInt32)(channels * 2);
        inFmt.mChannelsPerFrame = (UInt32)channels;
        inFmt.mBitsPerChannel = 16;

        AudioStreamBasicDescription outFmt = {0};
        outFmt.mSampleRate = rate;
        outFmt.mFormatID = kAudioFormatMPEG4AAC;
        outFmt.mFormatFlags = kMPEG4Object_AAC_LC;
        outFmt.mFramesPerPacket = 1024;
        outFmt.mChannelsPerFrame = (UInt32)channels;

        if (AudioConverterNew(&inFmt, &outFmt, &e->conv) != noErr || !e->conv) return NULL;
        UInt32 br = (UInt32)(bitrate >= 32000 ? bitrate : 96000);
        AudioConverterSetProperty(e->conv, kAudioConverterEncodeBitRate, sizeof(br), &br);
        int fi = td_aac_freq_index(rate);
        uint8_t ascBytes[2] = {
            (uint8_t)((2 << 3) | (fi >> 1)),
            (uint8_t)(((fi & 1) << 7) | (channels << 3))
        };
        e->asc = [NSData dataWithBytes:ascBytes length:2];
        return (__bridge_retained void *)e;
    }
}

int td_aenc_pcm(void *ctx, const int16_t *pcm, size_t samples, int64_t ptsUs) {
    @autoreleasepool {
        TDAudioEncoder *e = (__bridge TDAudioEncoder *)ctx;
        if (!e || !e->conv || !pcm || samples == 0 || (samples % (size_t)e->channels) != 0) return 0;
        if (!e->hasBasePts) { e->basePtsUs = ptsUs; e->hasBasePts = YES; }
        [e->fifo appendBytes:pcm length:samples * sizeof(int16_t)];
        td_aenc_drain(e, NO);
        return 1;
    }
}

void td_aenc_flush(void *ctx) {
    @autoreleasepool {
        TDAudioEncoder *e = (__bridge TDAudioEncoder *)ctx;
        if (e && e->conv) td_aenc_drain(e, YES);
    }
}

int td_aenc_csd(void *ctx, uint8_t *out, size_t cap, size_t *need) {
    @autoreleasepool {
        TDAudioEncoder *e = (__bridge TDAudioEncoder *)ctx;
        if (!e || !e->asc) return 0;
        if (need) *need = e->asc.length;
        if (out && cap >= e->asc.length) {
            memcpy(out, e->asc.bytes, e->asc.length);
            return 1;
        }
        return 2;
    }
}

int td_aenc_pop(void *ctx, uint8_t *out, size_t cap, size_t *need, int64_t *ptsUs) {
    @autoreleasepool {
        TDAudioEncoder *e = (__bridge TDAudioEncoder *)ctx;
        if (!e || e->packets.count == 0) return 0;
        TDVencPacket *pkt = e->packets[0];
        if (need) *need = pkt->data.length;
        if (ptsUs) *ptsUs = pkt->ptsUs;
        if (out && cap >= pkt->data.length) {
            memcpy(out, pkt->data.bytes, pkt->data.length);
            [e->packets removeObjectAtIndex:0];
            return 1;
        }
        return 2;
    }
}

void td_aenc_close(void *ctx) {
    @autoreleasepool {
        TDAudioEncoder *e = (__bridge_transfer TDAudioEncoder *)ctx;
        if (e && e->conv) {
            AudioConverterDispose(e->conv);
            e->conv = NULL;
        }
    }
}
