package tinydroid;

import android.graphics.ImageFormat;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.CaptureResult;
import android.hardware.camera2.ICameraDeviceCallbacks;
import android.hardware.camera2.ICameraDeviceUser;
import android.hardware.camera2.impl.CameraMetadataNative;
import android.hardware.camera2.impl.CaptureResultExtras;
import android.hardware.camera2.impl.PhysicalCaptureResultInfo;
import android.hardware.camera2.params.OutputConfiguration;
import android.hardware.camera2.params.SessionConfiguration;
import android.hardware.camera2.utils.SubmitInfo;
import android.os.Handler;
import android.os.Looper;
import android.os.RemoteException;
import android.os.ServiceSpecificException;
import android.util.SparseArray;
import android.view.Surface;
import java.util.ArrayDeque;
import java.util.Collection;
import static android.hardware.ICameraService.*;

abstract class CameraDevice extends ICameraDeviceUser.Stub {
    private static native long open(int id);
    private static native boolean start(long device);
    private static native long pull(long device, Surface[] targets, int quality, int orientation);
    private static native void pause(long device);
    private static native void close(long device);
    private static native int[] surfaceInfo(Surface surface);

    private static final int MAX_STREAMS = 4;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final SparseArray<Surface> streams = new SparseArray<>();
    private final ArrayDeque<Request> queue = new ArrayDeque<>();
    private final Runnable poll = this::poll;
    private Cameras service;
    private ICameraDeviceCallbacks callbacks;
    private CameraMetadataNative metadata;
    private int[] properties;
    private int cameraId, streamId, requestId;
    private long token, frame = -1;
    private boolean configuring;
    private Request repeating;

    private static final class Request {
        final int id, index;
        final Surface[] targets;
        final int quality, orientation;
        long last = -1;
        Request(int id, int index, Surface[] targets, int quality, int orientation) {
            this.id = id; this.index = index; this.targets = targets;
            this.quality = quality; this.orientation = orientation;
        }
    }

    void attach(Cameras service, int id, ICameraDeviceCallbacks callbacks, int[] properties, CameraMetadataNative metadata) {
        this.service = service;
        this.cameraId = id;
        this.callbacks = callbacks;
        this.properties = properties;
        this.metadata = metadata;
        token = open(id);
        if (token < 1) throw new ServiceSpecificException(token == -2 ? ERROR_PERMISSION_DENIED : token == -3 ? ERROR_CAMERA_IN_USE : ERROR_DISCONNECTED);
    }

    private static ServiceSpecificException invalid(String message) { return new ServiceSpecificException(ERROR_ILLEGAL_ARGUMENT, message); }
    private void checkOpen() { if (token == 0) throw new ServiceSpecificException(ERROR_DISCONNECTED); }

    public void disconnect() {
        synchronized (this) {
            if (token == 0) return;
            handler.removeCallbacks(poll);
            close(token);
            token = 0;
            queue.clear();
            repeating = null;
            streams.clear();
        }
        service.changed(cameraId, true);
    }

    public synchronized CameraMetadataNative getCameraInfo() { checkOpen(); return new CameraMetadataNative(metadata); }

    public synchronized void beginConfigure() {
        checkOpen();
        if (repeating != null || !queue.isEmpty()) throw new ServiceSpecificException(ERROR_INVALID_OPERATION, "Camera is active");
        configuring = true;
    }

    private boolean supports(Surface s) {
        int[] info = surfaceInfo(s);
        if (info == null || (info[2] != ImageFormat.PRIVATE && info[2] != ImageFormat.YUV_420_888 && info[2] != ImageFormat.JPEG)) return false;
        for (int i = 3; i < properties.length; i += 2) if (info[0] == properties[i] && info[1] == properties[i + 1]) return true;
        return false;
    }

    public synchronized int createStream(OutputConfiguration config) {
        checkOpen();
        Surface surface = config.getSurface();
        int[] info = surfaceInfo(surface);
        if (!configuring || config.getSurfaces().size() != 1 || config.isForPhysicalCamera() || streams.size() >= MAX_STREAMS || !supports(surface)) {
            android.util.Log.w("CameraDevice", "reject stream: configuring=" + configuring + " count=" + streams.size()
                    + " surfaces=" + config.getSurfaces().size() + " physical=" + config.isForPhysicalCamera()
                    + " info=" + java.util.Arrays.toString(info));
            throw invalid("Unsupported camera output");
        }
        int id = ++streamId;
        streams.put(id, surface);
        return id;
    }

    public synchronized void deleteStream(int id) {
        checkOpen();
        if (!configuring || streams.get(id) == null) throw invalid("Unknown camera stream");
        streams.remove(id);
    }

    public synchronized int[] endConfigure(int mode, CameraMetadataNative parameters) {
        checkOpen();
        if (!configuring || mode != NORMAL_MODE) throw invalid("Unsupported camera session mode");
        configuring = false;
        return new int[0];
    }

    public synchronized boolean isSessionConfigurationSupported(SessionConfiguration configuration) {
        checkOpen();
        if (configuration.getSessionType() != SessionConfiguration.SESSION_REGULAR || configuration.getInputConfiguration() != null
                || configuration.getOutputConfigurations().size() > MAX_STREAMS) return false;
        for (OutputConfiguration output : configuration.getOutputConfigurations()) {
            if (output.isForPhysicalCamera() || output.getSurfaces().size() != 1 || !supports(output.getSurface())) return false;
        }
        return true;
    }

    public synchronized CameraMetadataNative createDefaultRequest(int template) {
        checkOpen();
        if (template != TEMPLATE_PREVIEW && template != TEMPLATE_STILL_CAPTURE && template != TEMPLATE_RECORD) throw invalid("Unsupported capture template");
        CameraMetadataNative result = new CameraMetadataNative();
        result.set(CaptureRequest.CONTROL_MODE, CaptureRequest.CONTROL_MODE_AUTO);
        result.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON);
        result.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF);
        result.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_AUTO);
        result.set(CaptureRequest.CONTROL_CAPTURE_INTENT, template);
        result.set(CaptureRequest.JPEG_QUALITY, (byte) 90);
        result.set(CaptureRequest.JPEG_ORIENTATION, 0);
        return result;
    }

    public SubmitInfo submitRequest(CaptureRequest request, boolean repeat) { return submitRequestList(new CaptureRequest[] {request}, repeat); }

    public synchronized SubmitInfo submitRequestList(CaptureRequest[] requests, boolean repeat) {
        checkOpen();
        if (configuring || requests.length == 0 || requests.length + queue.size() > 8 || repeat && requests.length > 1)
            throw invalid("Unsupported request sequence");
        Request[] pending = new Request[requests.length];
        int id = ++requestId;
        for (int i = 0; i < requests.length; i++) {
            Collection<Surface> targets = requests[i].getTargets();
            if (targets.isEmpty()) throw invalid("Capture request has no output");
            for (Surface target : targets) {
                int[] info = surfaceInfo(target);
                if (streams.indexOfValue(target) < 0 || info == null) throw invalid("Capture request has an unconfigured output");
                if (repeat && info[2] == ImageFormat.JPEG) throw invalid("JPEG requires a single capture request");
            }
            Byte quality = requests[i].get(CaptureRequest.JPEG_QUALITY);
            Integer orientation = requests[i].get(CaptureRequest.JPEG_ORIENTATION);
            if (orientation != null && (orientation < 0 || orientation >= 360 || orientation % 90 != 0)) throw invalid("Invalid JPEG orientation");
            pending[i] = new Request(id, i, targets.toArray(new Surface[0]), quality == null ? 90 : quality & 255, orientation == null ? 0 : orientation);
        }
        if (!start(token)) throw new ServiceSpecificException(ERROR_DISCONNECTED);
        long last = repeat ? (repeating == null ? -1 : repeating.last) : frame + queue.size() + pending.length;
        if (repeat) repeating = pending[0]; else for (Request request : pending) queue.add(request);
        handler.removeCallbacks(poll);
        handler.post(poll);
        return new SubmitInfo(id, last);
    }

    public synchronized long cancelRequest(int id) {
        // Closing the session after a disconnect asks to cancel the repeating request that is already gone.
        if (token == 0) return frame;
        if (repeating == null || repeating.id != id) throw invalid("Unknown repeating request");
        long last = repeating.last;
        repeating = null;
        if (queue.isEmpty()) idle();
        return last;
    }

    public synchronized long flush() {
        checkOpen();
        long last = repeating == null ? -1 : repeating.last;
        repeating = null;
        // SubmitInfo already reserved these frame numbers. Report failures in poll order before idle.
        while (!queue.isEmpty()) {
            Request request = queue.remove();
            long number = ++frame;
            handler.post(() -> {
                synchronized (this) { if (token == 0) return; }
                try {
                    callbacks.onDeviceError(ICameraDeviceCallbacks.ERROR_CAMERA_REQUEST,
                            new CaptureResultExtras(request.id, request.index, 0, 0, number, 0, -1, null, -1, -1, -1));
                } catch (RemoteException e) { disconnect(); }
            });
        }
        idle();
        return last;
    }

    public synchronized void waitUntilIdle() {
        checkOpen();
        if (!queue.isEmpty() || repeating != null) throw new ServiceSpecificException(ERROR_INVALID_OPERATION, "Camera has pending requests");
    }

    public int createInputStream(int width, int height, int format) { throw invalid("Input streams are unsupported"); }
    public void updateOutputConfiguration(int id, OutputConfiguration config) { throw invalid("Output updates are unsupported"); }
    public void finalizeOutputConfigurations(int id, OutputConfiguration config) { throw invalid("Deferred outputs are unsupported"); }

    private void idle() {
        handler.removeCallbacks(poll);
        pause(token);
        handler.post(() -> {
            synchronized (this) { if (token == 0 || repeating != null || !queue.isEmpty()) return; }
            try { callbacks.onDeviceIdle(); } catch (RemoteException e) { disconnect(); }
        });
    }

    private void poll() {
        Request request;
        long timestamp, number;
        boolean empty;
        synchronized (this) {
            if (token == 0) return;
            request = queue.isEmpty() ? repeating : queue.peek();
            if (request == null) return;
            timestamp = pull(token, request.targets, request.quality, request.orientation);
            if (timestamp == 0) { handler.postDelayed(poll, 8); return; }
            number = timestamp > 0 ? ++frame : frame + 1;
            if (timestamp > 0) request.last = number;
            boolean queued = request == queue.peek();
            if (timestamp > 0 && queued) queue.remove();
            empty = queued && queue.isEmpty();
        }
        CaptureResultExtras extras = new CaptureResultExtras(request.id, request.index, 0, 0, number, 1, -1, null, number, -1, -1);
        try {
            if (timestamp < 0) {
                disconnect();
                callbacks.onDeviceError(timestamp == -2 ? ICameraDeviceCallbacks.ERROR_CAMERA_DISABLED : ICameraDeviceCallbacks.ERROR_CAMERA_DISCONNECTED, extras);
                return;
            }
            callbacks.onCaptureStarted(extras, timestamp);
            CameraMetadataNative result = new CameraMetadataNative();
            result.set(CaptureResult.SENSOR_TIMESTAMP, timestamp);
            callbacks.onResultReceived(result, extras, new PhysicalCaptureResultInfo[0]);
            if (empty) callbacks.onRequestQueueEmpty();
        } catch (RemoteException e) { disconnect(); return; }
        synchronized (this) {
            if (token == 0) return;
            if (repeating == null && queue.isEmpty()) idle(); else if (!handler.hasCallbacks(poll)) handler.postDelayed(poll, 8);
        }
    }
}
