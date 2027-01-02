package id.tinydroid.camera2;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.graphics.BitmapFactory;
import android.graphics.ImageFormat;
import android.graphics.SurfaceTexture;
import android.hardware.Camera;
import android.hardware.camera2.*;
import android.media.Image;
import android.media.ImageReader;
import android.os.Bundle;
import android.os.Handler;
import android.util.Log;
import android.util.Size;
import android.view.OrientationEventListener;
import android.view.Surface;
import java.util.Arrays;

public final class Probe extends Activity {
    private final Handler handler = new Handler();
    private CameraDevice camera;
    private CameraCaptureSession preview;
    private ImageReader reader;
    private SurfaceTexture texture;
    private Surface surface;
    private Image held;
    private int photos, texturesAfterPhoto = -1;
    private long lastTimestamp, lastFrame = -1;
    private int firstPixel = -1, results, textures, legacyId;
    private boolean moving, photoStarted, done;

    private void finishTest(String message) {
        if (done) return;
        done = true;
        Log.i("Camera2Probe", message);
        if (camera != null) camera.close();
        if (held != null) held.close();
        if (reader != null) reader.close();
        if (surface != null) surface.release();
        if (texture != null) texture.release();
    }

    public void onCreate(Bundle state) {
        super.onCreate(state);
        handler.postDelayed(() -> finishTest("FAIL timeout, results=" + results + ", textures=" + textures + ", moving=" + moving), 7500);
        // The device never turns, but it can say so at once: apps that wait for the
        // first orientation (to lock it while recording, for instance) must not wait for ever.
        OrientationEventListener orientation = new OrientationEventListener(this) {
            public void onOrientationChanged(int angle) {
                Log.i("Camera2Probe", "PASS orientation angle=" + angle);
                disable();
            }
        };
        Log.i("Camera2Probe", "orientation canDetect=" + orientation.canDetectOrientation());
        if (orientation.canDetectOrientation()) orientation.enable();
        else Log.i("Camera2Probe", "FAIL orientation cannot be detected");
        try {
            CameraManager manager = getSystemService(CameraManager.class);
            String[] ids = manager.getCameraIdList();
            Log.i("Camera2Probe", "IDs " + Arrays.toString(ids));
            if (ids.length == 0) { finishTest("PASS no cameras"); return; }
            legacyId = Integer.parseInt(ids[0]);
            CameraCharacteristics info = manager.getCameraCharacteristics(ids[0]);
            if (info.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AE) != 0
                    || info.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AWB) != 0
                    || info.getAvailableCaptureRequestKeys().contains(CaptureRequest.CONTROL_AE_REGIONS)
                    || info.getAvailableCaptureRequestKeys().contains(CaptureRequest.CONTROL_AWB_REGIONS))
                throw new AssertionError("Unsupported metering advertised");
            Size[] sizes = info.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP).getOutputSizes(ImageFormat.YUV_420_888);
            if (!Arrays.asList(sizes).contains(new Size(640, 480))) throw new AssertionError("VGA missing");
            boolean front = info.get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_FRONT;
            if (!getPackageManager().hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
                    || !getPackageManager().hasSystemFeature(front ? PackageManager.FEATURE_CAMERA_FRONT : PackageManager.FEATURE_CAMERA))
                throw new AssertionError("PackageManager facing disagrees with Camera2");
            boolean allowed = checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
            try {
                manager.openCamera(ids[0], new CameraDevice.StateCallback() {
                    public void onOpened(CameraDevice device) {
                        camera = device;
                        if (!allowed) { finishTest("FAIL opened without permission"); return; }
                        try {
                            Camera first = Camera.open(legacyId);
                            first.release();
                            finishTest("FAIL Camera1 opened during a Camera2 session");
                            return;
                        } catch (RuntimeException busy) {
                            Log.i("Camera2Probe", "PASS Camera1 excluded while Camera2 is open");
                        }
                        preview();
                    }
                    public void onDisconnected(CameraDevice device) { finishTest("FAIL disconnected"); }
                    public void onError(CameraDevice device, int code) { finishTest("FAIL camera error " + code); }
                }, handler);
            } catch (SecurityException denied) {
                finishTest(allowed ? "FAIL permission rejected" : "PASS permission denied");
            }
        } catch (Exception | AssertionError e) { finishTest("FAIL " + Log.getStackTraceString(e)); }
    }

    private void preview() {
        try {
            texture = new SurfaceTexture(false);
            texture.setDefaultBufferSize(640, 480);
            texture.setOnFrameAvailableListener(t -> {
                ++textures;
                if (texturesAfterPhoto >= 0 && textures > texturesAfterPhoto) {
                    finishTest("PASS JPEG rotation, maxImages, and preview after capture");
                    try {
                        Camera first = Camera.open(legacyId);
                        first.release();
                        Log.i("Camera2Probe", "PASS Camera1 can open after Camera2 closes");
                    } catch (RuntimeException e) { Log.e("Camera2Probe", "FAIL Camera2 left the camera busy", e); }
                } else completeIfReady();
            }, handler);
            surface = new Surface(texture);
            reader = ImageReader.newInstance(640, 480, ImageFormat.YUV_420_888, 2);
            reader.setOnImageAvailableListener(r -> {
                try (Image i = r.acquireLatestImage()) {
                    if (i == null) return;
                    if (i.getTimestamp() <= lastTimestamp) { finishTest("FAIL timestamp order"); return; }
                    lastTimestamp = i.getTimestamp();
                    int pixel = i.getPlanes()[0].getBuffer().get(0) & 255;
                    if (firstPixel < 0) firstPixel = pixel;
                    moving |= pixel != firstPixel;
                    completeIfReady();
                } catch (RuntimeException e) { finishTest("FAIL " + Log.getStackTraceString(e)); }
            }, handler);
            camera.createCaptureSession(Arrays.asList(surface, reader.getSurface()), new CameraCaptureSession.StateCallback() {
                public void onConfigureFailed(CameraCaptureSession session) { finishTest("FAIL configure"); }
                public void onConfigured(CameraCaptureSession session) {
                    preview = session;
                    try {
                        CaptureRequest.Builder request = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
                        request.addTarget(surface);
                        request.addTarget(reader.getSurface());
                        // Poll runs on this same looper, so both frames are still queued at flush.
                        CaptureRequest shot = request.build();
                        session.captureBurst(Arrays.asList(shot, shot), new CameraCaptureSession.CaptureCallback() {
                            private int failed;
                            public void onCaptureFailed(CameraCaptureSession current, CaptureRequest submitted, CaptureFailure failure) {
                                if (failure.getFrameNumber() <= lastFrame) { finishTest("FAIL reused aborted frame"); return; }
                                lastFrame = failure.getFrameNumber();
                                ++failed;
                            }
                            public void onCaptureSequenceCompleted(CameraCaptureSession current, int id, long last) {
                                if (failed != 2 || last != lastFrame) finishTest("FAIL incomplete burst cancellation");
                                else Log.i("Camera2Probe", "PASS cancelled burst and ordered failures");
                            }
                        }, handler);
                        session.abortCaptures();
                        session.setRepeatingRequest(request.build(), new CameraCaptureSession.CaptureCallback() {
                            public void onCaptureCompleted(CameraCaptureSession current, CaptureRequest submitted, TotalCaptureResult result) {
                                if (result.getFrameNumber() <= lastFrame || result.get(CaptureResult.SENSOR_TIMESTAMP) == null) {
                                    finishTest("FAIL capture result order or timestamp");
                                    return;
                                }
                                lastFrame = result.getFrameNumber();
                                ++results;
                                completeIfReady();
                            }
                        }, handler);
                    } catch (Exception e) { finishTest("FAIL " + Log.getStackTraceString(e)); }
                }
            }, handler);
        } catch (Exception e) { finishTest("FAIL " + Log.getStackTraceString(e)); }
    }

    private void completeIfReady() {
        if (done || photoStarted || !moving || results < 4 || textures < 4) return;
        photoStarted = true;
        Log.i("Camera2Probe", "PASS moving preview, texture callbacks and ordered capture results");
        handler.post(this::photo);
    }

    private void photo() {
        try {
            preview.stopRepeating();
            preview.close();
            reader.close();
            reader = ImageReader.newInstance(640, 480, ImageFormat.JPEG, 1);
            reader.setOnImageAvailableListener(r -> {
                try {
                    if (photos == 0) {
                        held = r.acquireNextImage();
                        if (held == null) return;
                        verifyJpeg(held);
                        ++photos;
                    } else if (photos == 1) {
                        try (Image tooMany = r.acquireNextImage()) {
                            finishTest("FAIL maxImages accepted a second open image");
                            return;
                        } catch (IllegalStateException expected) {
                            held.close();
                            held = null;
                        }
                        try (Image image = r.acquireNextImage()) {
                            if (image == null) { finishTest("FAIL image missing after release"); return; }
                            verifyJpeg(image);
                            ++photos;
                        }
                        texturesAfterPhoto = textures;
                    }
                } catch (RuntimeException | AssertionError e) { finishTest("FAIL " + Log.getStackTraceString(e)); }
            }, handler);
            camera.createCaptureSession(Arrays.asList(surface, reader.getSurface()), new CameraCaptureSession.StateCallback() {
                public void onConfigureFailed(CameraCaptureSession session) { finishTest("FAIL JPEG configure"); }
                public void onConfigured(CameraCaptureSession session) {
                    try {
                        CaptureRequest.Builder display = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
                        display.addTarget(surface);
                        session.setRepeatingRequest(display.build(), null, handler);
                        CaptureRequest.Builder request = camera.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE);
                        request.set(CaptureRequest.JPEG_ORIENTATION, 90);
                        request.addTarget(reader.getSurface());
                        CaptureRequest image = request.build();
                        session.captureBurst(Arrays.asList(image, image), null, handler);
                    } catch (Exception e) { finishTest("FAIL " + Log.getStackTraceString(e)); }
                }
            }, handler);
        } catch (Exception e) { finishTest("FAIL " + Log.getStackTraceString(e)); }
    }

    private static void verifyJpeg(Image image) {
        if (image.getPlanes().length != 1) throw new AssertionError("JPEG plane count");
        java.nio.ByteBuffer plane = image.getPlanes()[0].getBuffer();
        byte[] jpeg = new byte[plane.remaining()];
        plane.get(jpeg);
        BitmapFactory.Options info = new BitmapFactory.Options();
        info.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(jpeg, 0, jpeg.length, info);
        if (info.outWidth != 480 || info.outHeight != 640) throw new AssertionError("JPEG dimensions");
    }
}
