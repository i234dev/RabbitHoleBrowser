package dev.i234.rabbithole;

import android.app.Activity;
import android.app.ActivityManager;
import android.content.Intent;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import java.util.List;

/**
 * Shows the launch screen while the browser's process, which started this in
 * its last moments, ends; then opens the browser again. It has a process of
 * its own. Android lets nothing but the app in front open a window, so an
 * alarm set by a process that is gone cannot do this since Android 10.
 */
public final class RestartActivity extends Activity {
    private static final long STEP_MS = 50, LIMIT_MS = 5000;

    private final Handler timer = new Handler(Looper.getMainLooper());
    private final Runnable step = this::look;
    private long since;

    @Override
    protected void onResume() {
        super.onResume();
        since = SystemClock.uptimeMillis();
        timer.post(step);
    }

    private void look() {
        // (Past the limit it is another one: some phones start apps ahead of time.)
        if (browserRuns() && SystemClock.uptimeMillis() - since < LIMIT_MS) {
            timer.postDelayed(step, STEP_MS);
            return;
        }
        try {
            Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
            if (launch != null) startActivity(launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK));
        } catch (RuntimeException e) {
            // The user can start the app again from the launcher.
        }
        finishAndRemoveTask();
    }

    /** Is there a process of the app with the name of the package, the browser's? */
    private boolean browserRuns() {
        List<ActivityManager.RunningAppProcessInfo> all = ((ActivityManager) getSystemService(ACTIVITY_SERVICE)).getRunningAppProcesses();
        if (all == null) return false;
        for (ActivityManager.RunningAppProcessInfo process : all) {
            if (getPackageName().equals(process.processName)) return true;
        }
        return false;
    }

    /** The user went elsewhere meanwhile: nothing opens over that. */
    @Override
    protected void onStop() {
        super.onStop();
        timer.removeCallbacks(step);
        if (!isChangingConfigurations()) finishAndRemoveTask();
    }

    /** Its process has nothing else to do. */
    @Override
    protected void onDestroy() {
        super.onDestroy();
        if (!isChangingConfigurations()) System.exit(0);
    }
}
