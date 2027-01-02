package tinydroid;

import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.hardware.Camera;
import android.hardware.CameraInfo;
import android.hardware.CameraStatus;
import android.hardware.ICameraService;
import android.hardware.ICameraServiceListener;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.CaptureResult;
import android.hardware.camera2.ICameraDeviceCallbacks;
import android.hardware.camera2.ICameraDeviceUser;
import android.hardware.camera2.impl.CameraMetadataNative;
import android.hardware.camera2.utils.ConcurrentCameraIdCombination;
import android.hardware.camera2.params.StreamConfiguration;
import android.hardware.camera2.params.StreamConfigurationDuration;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.RemoteException;
import android.os.ServiceSpecificException;
import android.util.Range;
import android.util.Rational;
import android.util.Size;
import java.util.ArrayList;

abstract class Cameras extends ICameraService.Stub {
    private final ArrayList<ICameraServiceListener> listeners = new ArrayList<>();
    private final Handler handler = new Handler(Looper.getMainLooper());
    private static native int[] properties(int id);
    private static native boolean isBusy();

    public int getNumberOfCameras(int type) { return Camera.getNumberOfCameras(); }

    public CameraStatus[] addListener(ICameraServiceListener listener) {
        if (listener == null) throw new ServiceSpecificException(ERROR_ILLEGAL_ARGUMENT);
        synchronized (listeners) { if (!listeners.contains(listener)) listeners.add(listener); }
        CameraStatus[] statuses = new CameraStatus[Camera.getNumberOfCameras()];
        for (int i = 0; i < statuses.length; i++) {
            CameraStatus camera = new CameraStatus();
            camera.cameraId = Integer.toString(i);
            camera.status = isBusy() ? ICameraServiceListener.STATUS_NOT_AVAILABLE : ICameraServiceListener.STATUS_PRESENT;
            camera.unavailablePhysicalCameras = new String[0];
            statuses[i] = camera;
        }
        return statuses;
    }

    public void removeListener(ICameraServiceListener listener) { synchronized (listeners) { listeners.remove(listener); } }

    void changed(int id, boolean available) {
        handler.post(() -> {
            ArrayList<ICameraServiceListener> copy;
            synchronized (listeners) { copy = new ArrayList<>(listeners); }
            int status = available ? ICameraServiceListener.STATUS_PRESENT : ICameraServiceListener.STATUS_NOT_AVAILABLE;
            for (ICameraServiceListener listener : copy) {
                try { listener.onStatusChanged(status, Integer.toString(id)); }
                catch (RemoteException e) { removeListener(listener); }
            }
        });
    }
    public ConcurrentCameraIdCombination[] getConcurrentCameraIds() { return new ConcurrentCameraIdCombination[0]; }

    private static int id(String name) {
        try {
            int id = Integer.parseInt(name);
            if (id >= 0 && id < Camera.getNumberOfCameras() && Integer.toString(id).equals(name)) return id;
        } catch (NumberFormatException ignored) {}
        throw new ServiceSpecificException(ERROR_ILLEGAL_ARGUMENT, "Unknown camera ID");
    }

    public boolean supportsCameraApi(String name, int api) {
        id(name);
        return api == API_VERSION_1 || api == API_VERSION_2;
    }

    public CameraInfo getCameraInfo(int id) {
        CameraInfo camera = new CameraInfo();
        camera.info = new Camera.CameraInfo();
        try { Camera.getCameraInfo(id, camera.info); }
        catch (RuntimeException e) { throw new ServiceSpecificException(ERROR_ILLEGAL_ARGUMENT, "Unknown camera ID"); }
        return camera;
    }

    private static native String legacyParameters(int id);

    public String getLegacyParameters(int id) {
        String params = legacyParameters(id);
        if (params == null) throw new ServiceSpecificException(ERROR_ILLEGAL_ARGUMENT, "Unknown camera ID");
        return params;
    }

    public CameraMetadataNative getCameraCharacteristics(String name) {
        return characteristics(readProperties(id(name)));
    }

    private static int[] readProperties(int id) {
        int[] p = properties(id);
        if (p == null) throw new ServiceSpecificException(ERROR_DISCONNECTED);
        return p;
    }

    @SuppressWarnings("unchecked")
    static CameraMetadataNative characteristics(int[] p) {
        CameraMetadataNative m = new CameraMetadataNative();
        ArrayList<Integer> keys = new ArrayList<>();
        int w = p[p.length - 2], h = p[p.length - 1], fps = p[2];
        put(m, keys, CameraCharacteristics.LENS_FACING, p[0] != 0 ? CameraCharacteristics.LENS_FACING_FRONT : CameraCharacteristics.LENS_FACING_BACK);
        put(m, keys, CameraCharacteristics.SENSOR_ORIENTATION, p[1]);
        put(m, keys, CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL, CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY);
        put(m, keys, CameraCharacteristics.FLASH_INFO_AVAILABLE, false);
        put(m, keys, CameraCharacteristics.SENSOR_INFO_PIXEL_ARRAY_SIZE, new Size(w, h));
        put(m, keys, CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE, new Rect(0, 0, w, h));
        put(m, keys, CameraCharacteristics.SENSOR_INFO_TIMESTAMP_SOURCE, CameraCharacteristics.SENSOR_INFO_TIMESTAMP_SOURCE_UNKNOWN);
        put(m, keys, CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM, 1f);
        put(m, keys, CameraCharacteristics.REQUEST_PARTIAL_RESULT_COUNT, 1);
        put(m, keys, CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES, new int[0]);
        put(m, keys, CameraCharacteristics.CONTROL_AE_AVAILABLE_MODES, new int[] {CameraCharacteristics.CONTROL_AE_MODE_ON});
        put(m, keys, CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES, new int[] {CameraCharacteristics.CONTROL_AF_MODE_OFF});
        put(m, keys, CameraCharacteristics.CONTROL_AWB_AVAILABLE_MODES, new int[] {CameraCharacteristics.CONTROL_AWB_MODE_AUTO});
        put(m, keys, CameraCharacteristics.CONTROL_AVAILABLE_MODES, new int[] {CameraCharacteristics.CONTROL_MODE_AUTO});
        put(m, keys, CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES, (Range<Integer>[]) new Range<?>[] {new Range<>(fps, fps)});
        put(m, keys, CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE, new Range<>(0, 0));
        put(m, keys, CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP, new Rational(0, 1));
        put(m, keys, CameraCharacteristics.CONTROL_MAX_REGIONS, new int[] {0, 0, 0});
        put(m, keys, CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE, new Range<>(1f, 1f));
        put(m, keys, CameraCharacteristics.CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES, new int[] {CameraCharacteristics.CONTROL_VIDEO_STABILIZATION_MODE_OFF});
        int[] formats = {ImageFormat.PRIVATE, ImageFormat.YUV_420_888, CameraMetadataNative.NATIVE_JPEG_FORMAT};
        StreamConfiguration[] streams = new StreamConfiguration[(p.length - 3) / 2 * formats.length];
        StreamConfigurationDuration[] durations = new StreamConfigurationDuration[streams.length];
        int n = 0;
        for (int format : formats) for (int i = 3; i < p.length; i += 2) {
            streams[n] = new StreamConfiguration(format, p[i], p[i + 1], false);
            durations[n++] = new StreamConfigurationDuration(format, p[i], p[i + 1], (1_000_000_000L + fps - 1) / fps);
        }
        put(m, keys, CameraCharacteristics.SCALER_AVAILABLE_STREAM_CONFIGURATIONS, streams);
        put(m, keys, CameraCharacteristics.SCALER_AVAILABLE_MIN_FRAME_DURATIONS, durations);
        put(m, keys, CameraCharacteristics.SCALER_AVAILABLE_STALL_DURATIONS, new StreamConfigurationDuration[0]);
        put(m, keys, CameraCharacteristics.REQUEST_AVAILABLE_REQUEST_KEYS, new int[] {
            tag(CaptureRequest.CONTROL_MODE.getName()), tag(CaptureRequest.CONTROL_AE_MODE.getName()),
            tag(CaptureRequest.CONTROL_AF_MODE.getName()), tag(CaptureRequest.CONTROL_AWB_MODE.getName()),
            tag(CaptureRequest.CONTROL_CAPTURE_INTENT.getName()), tag(CaptureRequest.JPEG_QUALITY.getName()),
            tag(CaptureRequest.JPEG_ORIENTATION.getName())
        });
        put(m, keys, CameraCharacteristics.REQUEST_AVAILABLE_RESULT_KEYS, new int[] {tag(CaptureResult.SENSOR_TIMESTAMP.getName())});
        keys.add(tag(CameraCharacteristics.REQUEST_AVAILABLE_CHARACTERISTICS_KEYS.getName()));
        int[] available = new int[keys.size()];
        for (int i = 0; i < available.length; i++) available[i] = keys.get(i);
        m.set(CameraCharacteristics.REQUEST_AVAILABLE_CHARACTERISTICS_KEYS, available);
        return m;
    }

    private static int tag(String name) { return CameraMetadataNative.getTag(name); }
    private static <T> void put(CameraMetadataNative m, ArrayList<Integer> keys, CameraCharacteristics.Key<T> key, T value) {
        m.set(key, value);
        keys.add(tag(key.getName()));
    }

    public ICameraDeviceUser connectDevice(ICameraDeviceCallbacks callbacks, String name, String pkg, String feature, int uid) {
        if (callbacks == null || uid != USE_CALLING_UID) throw new ServiceSpecificException(ERROR_ILLEGAL_ARGUMENT);
        int id = id(name);
        int[] p = readProperties(id);
        CameraMetadataNative m = characteristics(p);
        CameraDevice device = Sys.implement(CameraDevice.class);
        device.attach(this, id, callbacks, p, m);
        changed(id, false);
        return device;
    }
    public void setTorchMode(String name, boolean enabled, IBinder token) {
        id(name);
        throw new ServiceSpecificException(ERROR_ILLEGAL_ARGUMENT, "Camera has no torch");
    }
}
