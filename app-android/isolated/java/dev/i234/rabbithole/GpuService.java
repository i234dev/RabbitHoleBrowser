package dev.i234.rabbithole;

import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteException;
import android.util.Log;

import java.io.IOException;
import java.util.concurrent.atomic.AtomicBoolean;

/** Draws WebGL for every page in a process of its own. Never an Activity. */
public final class GpuService extends Service {
    static final String DESCRIPTOR = "dev.i234.rabbithole.IGpu";
    static final int START = IBinder.FIRST_CALL_TRANSACTION;
    private static final String TAG = "RHGpu";
    private static final AtomicBoolean started = new AtomicBoolean();

    private static native boolean startGpuNative(int fd);

    /** Only where the manifest put this service: never the browser's process. */
    private boolean ownProcess() {
        return !getPackageName().equals(processName());
    }

    private static String processName() {
        try (java.io.FileInputStream in = new java.io.FileInputStream("/proc/self/cmdline")) {
            byte[] name = new byte[256];
            int read = Math.max(in.read(name), 0), end = 0;
            while (end < read && name[end] != 0) end++;
            return new String(name, 0, end, java.nio.charset.StandardCharsets.UTF_8);
        } catch (IOException e) {
            return "";
        }
    }

    private final Binder binder = new Binder() {
        @Override protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (code != START) return super.onTransact(code, data, reply, flags);
            data.enforceInterface(DESCRIPTOR);
            if (Binder.getCallingUid() != Process.myUid() || !processName().endsWith(":gpu")) {
                throw new SecurityException("Invalid GPU service binding");
            }
            if (!started.compareAndSet(false, true)) return false;
            boolean running = false;
            try (ParcelFileDescriptor socket = ParcelFileDescriptor.CREATOR.createFromParcel(data)) {
                System.loadLibrary("rabbithole");
                running = startGpuNative(socket.getFd());
            } catch (IOException | RuntimeException | LinkageError e) {
                Log.e(TAG, "GPU service start failed", e);
            }
            if (!running) exit();
            return running;
        }
    };

    private void exit() {
        if (ownProcess()) Process.killProcess(Process.myPid());
    }

    @Override public IBinder onBind(Intent intent) {
        return ownProcess() ? binder : null;
    }

    @Override public boolean onUnbind(Intent intent) {
        exit();
        return false;
    }
}
