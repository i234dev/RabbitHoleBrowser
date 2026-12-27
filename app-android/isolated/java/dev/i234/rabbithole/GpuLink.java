package dev.i234.rabbithole;

import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.RemoteException;
import android.util.Log;

import java.io.IOException;

/**
 * The browser's binding of the GPU service. One object is one process: it is
 * never handed to a restarted one. Everything but the constructor runs on the
 * main thread. Closing the socket is how the native side learns of a failure.
 */
final class GpuLink implements ServiceConnection {
    private static final String TAG = "RHGpu";
    final int id;
    private final Context context;
    private ParcelFileDescriptor socket;
    private boolean bound;
    private boolean closed;

    GpuLink(Context context, int id, ParcelFileDescriptor socket) {
        this.context = context;
        this.id = id;
        this.socket = socket;
    }

    void bind() {
        if (closed) return;
        try {
            bound = true;
            if (context.bindService(new Intent(context, GpuService.class), this, Context.BIND_AUTO_CREATE)) return;
            Log.e(TAG, "GPU service binding refused");
        } catch (RuntimeException e) {
            Log.e(TAG, "GPU service binding failed", e);
        }
        close();
    }

    @Override public void onServiceConnected(ComponentName name, IBinder service) {
        if (closed || socket == null) {
            close();
            return;
        }
        Parcel request = Parcel.obtain();
        try {
            request.writeInterfaceToken(GpuService.DESCRIPTOR);
            socket.writeToParcel(request, 0);
            if (service.transact(GpuService.START, request, null, IBinder.FLAG_ONEWAY)) {
                closeSocket();
                return;
            }
        } catch (RemoteException | RuntimeException e) {
            Log.e(TAG, "GPU service start failed", e);
        } finally {
            request.recycle();
        }
        close();
    }

    @Override public void onServiceDisconnected(ComponentName name) { close(); }
    @Override public void onBindingDied(ComponentName name) { close(); }
    @Override public void onNullBinding(ComponentName name) { close(); }

    void close() {
        closed = true;
        closeSocket();
        if (!bound) return;
        bound = false;
        try {
            context.unbindService(this);
        } catch (IllegalArgumentException e) {
            Log.w(TAG, "GPU service was never bound", e);
        }
    }

    private void closeSocket() {
        if (socket == null) return;
        try {
            socket.close();
        } catch (IOException e) {
            Log.w(TAG, "Closing GPU socket", e);
        }
        socket = null;
    }
}
