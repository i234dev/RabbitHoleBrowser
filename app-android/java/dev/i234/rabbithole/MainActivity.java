package dev.i234.rabbithole;

import android.app.NativeActivity;
import android.content.Intent;

/**
 * The browser's activity: a NativeActivity that also forwards links sent
 * by other apps (onNewIntent) and memory pressure (onTrimMemory) to the
 * native library. The natives are registered from Rust at startup
 * (RegisterNatives), so a callback that arrives before that is ignored.
 */
public class MainActivity extends NativeActivity {
    private static native void nativeIntent(String url);

    private static native void nativeTrim(int level);

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) {
            return;
        }
        String data = intent.getDataString();
        if (data == null || data.isEmpty()) {
            return;
        }
        try {
            nativeIntent(data);
            // Handled: a recreated activity must not open it again.
            setIntent(new Intent());
        } catch (UnsatisfiedLinkError e) {
            // The native side is not up yet: it reads getIntent() when it starts.
        }
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        try {
            nativeTrim(level);
        } catch (UnsatisfiedLinkError e) {
            // Native side not registered yet.
        }
    }
}
