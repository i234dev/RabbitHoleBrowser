package dev.i234.rabbithole;

import android.Manifest;
import android.app.AlertDialog;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ActivityNotFoundException;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.media.MediaScannerConnection;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.provider.MediaStore;
import android.provider.Settings;
import android.view.MotionEvent;
import android.webkit.MimeTypeMap;
import android.widget.Button;
import android.widget.Toast;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayDeque;
import java.util.Locale;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * The browser's activity: a NativeActivity that also forwards links sent
 * by other apps (onNewIntent) and memory pressure (onTrimMemory) to the
 * native library. The natives are registered from Rust at startup
 * (RegisterNatives). Keep early VIEW links until that handoff.
 */
public class MainActivity extends RendererActivity {
    private static native void nativeIntent(String url);

    private static native boolean nativeTrim(int level);

    private static native void nativeVisible(boolean visible);

    private static native void nativeNight(boolean night);

    private static native void nativeBack();

    private static native void nativeIsolationConfirmed();

    private static native void nativePrivateReady(long ticket, boolean ready);

    private static native void nativeImeEdit(long session, int n, int what, String text, int a, int b);

    private static native void nativeImeKey(long session, int key, boolean down);

    /** An edit of the on-screen keyboard. */
    static void imeEdit(long session, int n, int what, String text, int a, int b) {
        try {
            nativeImeEdit(session, n, what, text, a, b);
        } catch (UnsatisfiedLinkError e) {
            // No session starts before the native side is registered.
        }
    }

    static void imeKey(long session, int key, boolean down) {
        try {
            nativeImeKey(session, key, down);
        } catch (UnsatisfiedLinkError e) {
            // As above.
        }
    }

    private TextInputView textInput;

    /** The field that has the keyboard, told by the native side. */
    public final void textStart(long session, int kind, int options, String before, String selected, String after) {
        runOnUiThread(() -> textInput.start(session, kind, options, before, selected, after));
    }

    public final void textNow(long session, int n, String before, String selected, String after, boolean fromStart, boolean toEnd, boolean composing) {
        runOnUiThread(() -> textInput.now(session, n, before, selected, after, fromStart, toEnd, composing));
    }

    public final void textStop() {
        runOnUiThread(() -> textInput.stop());
    }

    public final void showKeyboard(boolean on) {
        runOnUiThread(() -> textInput.show(on));
    }

    // Owned by the UI thread. A delayed frame or timeout from one visit
    // must never expose or open the next one.
    private long secureOwner;
    private long waitingForSecure;
    private boolean addedSecureFlag;

    /** Called by winit. Do not let the browser paint private pixels until
     * the window has been laid out with FLAG_SECURE. */
    public final void protectPrivateWindow(long ticket) {
        runOnUiThread(() -> {
            waitingForSecure = ticket;
            secureOwner = ticket;
            try {
                android.view.Window window = getWindow();
                final int flag = android.view.WindowManager.LayoutParams.FLAG_SECURE;
                if ((window.getAttributes().flags & flag) == 0) {
                    addedSecureFlag = true;
                    window.addFlags(flag);
                }
                android.view.View decor = window.getDecorView();
                android.view.ViewTreeObserver observer = decor.getViewTreeObserver();
                observer.addOnPreDrawListener(new android.view.ViewTreeObserver.OnPreDrawListener() {
                    @Override public boolean onPreDraw() {
                        if (observer.isAlive()) observer.removeOnPreDrawListener(this);
                        finishProtection(ticket, decor.isAttachedToWindow() && hasWindowFocus()
                                && !isFinishing() && !isDestroyed() && (window.getAttributes().flags & flag) != 0);
                        return true;
                    }
                });
                decor.invalidate();
                holdTimer.postDelayed(() -> finishProtection(ticket, false), 2000);
            } catch (RuntimeException e) {
                finishProtection(ticket, false);
            }
        });
    }

    private void finishProtection(long ticket, boolean ready) {
        if (waitingForSecure != ticket) return;
        waitingForSecure = 0;
        try {
            nativePrivateReady(ticket, ready);
        } catch (UnsatisfiedLinkError e) {
            // Registration failed. No private frame can have been requested.
            releasePrivateWindow(ticket);
        }
    }

    /** The browser has posted a full normal frame. Let it reach the
     * compositor before restoring screenshots, even on a quick reopen. */
    public final void releasePrivateWindow(long ticket) {
        runOnUiThread(() -> {
            if (secureOwner != ticket) return;
            waitingForSecure = 0;
            android.view.View decor = getWindow().getDecorView();
            decor.postOnAnimation(() -> decor.postOnAnimation(() -> {
                if (secureOwner != ticket || isDestroyed()) return;
                secureOwner = 0;
                if (addedSecureFlag) {
                    getWindow().clearFlags(android.view.WindowManager.LayoutParams.FLAG_SECURE);
                    addedSecureFlag = false;
                }
            }));
        });
    }

    private final ArrayDeque<String> launchLinks = new ArrayDeque<>();
    private boolean linksReady;
    private AlertDialog isolationDialog;

    private static final String BROWSER_PACKAGE = "dev.i234.rabbithole";
    private static final String RENDERER_PREFS = "renderer_mode";
    private static final String ALLOW_IN_PROCESS = "allow_in_process_content";

    /** Called once by the browser at startup. Lab and Preview use build flags. */
    public final boolean allowInProcessContent() {
        if (!BROWSER_PACKAGE.equals(getPackageName())) return false;
        try {
            return getSharedPreferences(RENDERER_PREFS, MODE_PRIVATE).getBoolean(ALLOW_IN_PROCESS, false);
        } catch (RuntimeException e) {
            return false;
        }
    }

    /** The user turned the system's animations off. */
    public final boolean reducedMotion() {
        return Settings.Global.getFloat(getContentResolver(), Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f;
    }

    /** The current process never switches mode. All tabs use the new mode
     * together on the next launch, even when restoring the previous session. */
    public final void confirmIsolationChange(boolean isolated) {
        runOnUiThread(() -> {
            if (!BROWSER_PACKAGE.equals(getPackageName()) || isFinishing() || isDestroyed()
                    || !hasWindowFocus() || isolationDialog != null) return;
            String change = isolated
                    ? "Web pages and embedded sites will run inside the browser process. "
                        + "This reduces protection for all tabs. Use this mode only for testing."
                    : "Web pages and cross-site frames will run in isolated processes again.";
            AlertDialog dialog = new AlertDialog.Builder(this)
                    .setTitle(isolated ? "Turn off site isolation?" : "Turn on site isolation?")
                    .setMessage(change + "\n\nRabbitHole will close. Unsaved work and active downloads "
                            + "may be lost. Reopen the app to apply the change.")
                    .setNegativeButton(android.R.string.cancel, null)
                    .setPositiveButton(isolated ? "Turn off and close" : "Turn on and close", (d, button) -> {
                        if (isolationDialog != d || isFinishing() || isDestroyed()) return;
                        try {
                            // Quit through winit first. Direct finish() would block
                            // NativeActivity.onDestroy waiting for android_main.
                            nativeIsolationConfirmed();
                        } catch (UnsatisfiedLinkError e) {
                            Toast.makeText(this, "Could not change site isolation.",
                                    Toast.LENGTH_LONG).show();
                        }
                    })
                    .create();
            isolationDialog = dialog;
            dialog.setOnDismissListener(d -> {
                if (isolationDialog == d) isolationDialog = null;
            });
            dialog.show();
            Button confirm = dialog.getButton(AlertDialog.BUTTON_POSITIVE);
            confirm.setFilterTouchesWhenObscured(true);
            if (Build.VERSION.SDK_INT >= 29) {
                confirm.setOnTouchListener((v, event) ->
                        (event.getFlags() & MotionEvent.FLAG_WINDOW_IS_PARTIALLY_OBSCURED) != 0);
            }
        });
    }

    /** Called on the browser event thread after native confirmation. */
    public final boolean saveRendererMode(boolean isolate) {
        if (!BROWSER_PACKAGE.equals(getPackageName())) return false;
        try {
            // onDestroy ends this process. Persist before finishing the task.
            android.content.SharedPreferences.Editor edit =
                    getSharedPreferences(RENDERER_PREFS, MODE_PRIVATE).edit();
            if (isolate) edit.remove(ALLOW_IN_PROCESS);
            else edit.putBoolean(ALLOW_IN_PROCESS, true);
            return edit.commit();
        } catch (RuntimeException e) {
            return false;
        }
    }

    /** Longest the window is held undrawn while no frame has been posted. */
    private static final int HOLD_LIMIT_MS = 2000;

    /**
     * True while the window must not report itself drawn: until then the
     * system keeps the launch screen (or what it showed before) instead of
     * a native surface with no buffer, which shows black.
     */
    private volatile boolean holdFrame;

    private final android.os.Handler holdTimer = new android.os.Handler(android.os.Looper.getMainLooper());
    private final Runnable holdLimit = () -> holdFrame = false;

    /**
     * Hold the window for at most the limit. The timer does not depend on
     * the window: it also runs when no surface ever follows.
     */
    private void holdWindow() {
        holdFrame = true;
        holdTimer.removeCallbacks(holdLimit);
        holdTimer.postDelayed(holdLimit, HOLD_LIMIT_MS);
    }

    /** Called by the native side, from any thread, once it posted a frame. */
    public void revealContent() {
        holdFrame = false;
    }

    @Override
    public void surfaceCreated(android.view.SurfaceHolder holder) {
        // A new surface starts empty, whatever was posted to the one before.
        // Held before the native side hears of it, so its reveal comes after.
        holdWindow();
        super.surfaceCreated(holder);
    }

    @Override
    protected void onCreate(Bundle state) {
        // NativeActivity needs an explicit component, but no incoming extras
        // or URI grants are needed to open an ordinary web link. When Android
        // brings back an activity it ended, it hands over the link that once
        // started it: that one was opened then, and is in the session.
        if (state == null) forwardLink(getIntent());
        setIntent(new Intent(this, getClass()).setAction(Intent.ACTION_MAIN));
        holdWindow();
        super.onCreate(state);
        // NativeActivity takes back what the manifest says: with a text field in
        // the window some phones would open the keyboard at each start.
        getWindow().setSoftInputMode(android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE
                | android.view.WindowManager.LayoutParams.SOFT_INPUT_STATE_HIDDEN);
        textInput = new TextInputView(this);
        addContentView(textInput, new android.view.ViewGroup.LayoutParams(1, 1));
        // A cancelled pre-draw is retried at the next frame, so the flag is
        // seen without any further call.
        getWindow().getDecorView().getViewTreeObserver().addOnPreDrawListener(() -> !holdFrame);
        // Replace the launch screen logo (the starting window background)
        // with plain Void so it never shows behind the native surface.
        getWindow().setBackgroundDrawable(new android.graphics.drawable.ColorDrawable(0xFF090F19));
    }

    @Override
    protected void onStart() {
        // Before super, which wakes the event loop: what waited there since the
        // app was hidden (memory levels) must find it on its way back.
        try {
            nativeVisible(true);
        } catch (UnsatisfiedLinkError e) {
            // Native side not registered yet: it starts in the foreground.
        }
        tellNight(getResources().getConfiguration());
        super.onStart();
    }

    @Override
    public void onConfigurationChanged(android.content.res.Configuration config) {
        super.onConfigurationChanged(config);
        tellNight(config);
    }

    /** The system went to its light or dark mode (the activity stays). */
    private static void tellNight(android.content.res.Configuration config) {
        int mode = config.uiMode & android.content.res.Configuration.UI_MODE_NIGHT_MASK;
        try {
            nativeNight(mode == android.content.res.Configuration.UI_MODE_NIGHT_YES);
        } catch (UnsatisfiedLinkError e) {
            // Native side not registered yet: it reads the mode at its start.
        }
    }

    @Override
    protected void onStop() {
        if (isolationDialog != null) {
            isolationDialog.dismiss();
            isolationDialog = null;
        }
        try {
            nativeVisible(false);
        } catch (UnsatisfiedLinkError e) {
            // Native side not registered yet.
        }
        super.onStop();
    }

    /**
     * Back: the native side closes a menu, goes back in history or calls
     * sendToBackground(). Never finish the activity: a finished NativeActivity
     * cannot be started again in the same process (winit's event loop is
     * created once).
     */
    @Override
    public void onBackPressed() {
        try {
            nativeBack();
        } catch (UnsatisfiedLinkError e) {
            moveTaskToBack(true);
        }
    }

    /** Relaunch the app shortly after this process ends (last resort). */
    public void scheduleRestart() {
        try {
            Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
            if (launch == null) {
                return;
            }
            launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
            int flags = PendingIntent.FLAG_CANCEL_CURRENT | (Build.VERSION.SDK_INT >= 23 ? PendingIntent.FLAG_IMMUTABLE : 0);
            PendingIntent pi = PendingIntent.getActivity(this, 4103, launch, flags);
            ((android.app.AlarmManager) getSystemService(Context.ALARM_SERVICE)).set(android.app.AlarmManager.RTC, System.currentTimeMillis() + 500, pi);
        } catch (RuntimeException e) {
            // The user can start the app again from the launcher.
        }
    }

    /**
     * A fullscreen page (video player): hide the status and navigation bars
     * (they come back with an edge swipe, transiently) and draw into the
     * display cutout. Called by the native side.
     */
    public void setImmersive(boolean on) {
        runOnUiThread(() -> {
            android.view.Window window = getWindow();
            android.view.View decor = window.getDecorView();
            if (Build.VERSION.SDK_INT >= 28) {
                android.view.WindowManager.LayoutParams lp = window.getAttributes();
                lp.layoutInDisplayCutoutMode = on
                        ? android.view.WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
                        : android.view.WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_DEFAULT;
                window.setAttributes(lp);
            }
            if (on) {
                decor.setSystemUiVisibility(android.view.View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        | android.view.View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                        | android.view.View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                        | android.view.View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        | android.view.View.SYSTEM_UI_FLAG_FULLSCREEN
                        | android.view.View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY);
            } else {
                decor.setSystemUiVisibility(lightBarFlags());
            }
        });
    }

    /** Whether the browser chrome is light (dark system bar icons). */
    private volatile boolean lightBars;

    private int lightBarFlags() {
        int flags = android.view.View.SYSTEM_UI_FLAG_VISIBLE;
        if (lightBars) {
            flags |= android.view.View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR;
            if (Build.VERSION.SDK_INT >= 26) {
                flags |= android.view.View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
            }
        }
        return flags;
    }

    /**
     * Match the system bars to the chrome theme, which may differ from the
     * system theme: icon colour (light flags) and an opaque navigation bar
     * in the bottom toolbar's colour, so the platform does not tint the
     * icons for a different background. Called by the native side when the
     * theme changes.
     */
    public void setLightSystemBars(boolean light, int navigationBarColor) {
        lightBars = light;
        runOnUiThread(() -> {
            android.view.Window window = getWindow();
            window.clearFlags(android.view.WindowManager.LayoutParams.FLAG_TRANSLUCENT_NAVIGATION);
            window.addFlags(android.view.WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
            window.setNavigationBarColor(navigationBarColor);
            android.view.View decor = window.getDecorView();
            int both = android.view.View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
                    | android.view.View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
            int keep = decor.getSystemUiVisibility() & ~both;
            decor.setSystemUiVisibility(keep | (lightBarFlags() & both));
        });
    }

    /** The orientation in effect before a page locked one (valid while a page lock is active). */
    private boolean orientationLocked;
    private int savedOrientation = -1;
    private int savedRotation;
    private final Runnable releaseToSensor = () -> {
        if (!orientationLocked) {
            setRequestedOrientation(android.content.pm.ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);
        }
    };

    /**
     * Lock the orientation a fullscreen page asked for (an
     * ActivityInfo.SCREEN_ORIENTATION_* value), or release it (-1). The
     * state before the first lock is saved and restored at the release:
     * when it was automatic, the rotation the screen had is applied right
     * away (a phone lying flat gives the sensor nothing to rotate to) and
     * the sensor takes over a moment later.
     */
    public void setOrientation(int orientation) {
        runOnUiThread(() -> {
            getWindow().getDecorView().removeCallbacks(releaseToSensor);
            if (orientation != -1) {
                if (!orientationLocked) {
                    orientationLocked = true;
                    savedOrientation = getRequestedOrientation();
                    savedRotation = getWindowManager().getDefaultDisplay().getRotation();
                }
                setRequestedOrientation(orientation);
                return;
            }
            if (!orientationLocked) {
                return;
            }
            orientationLocked = false;
            int saved = savedOrientation;
            boolean automatic = saved == android.content.pm.ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                    || saved == android.content.pm.ActivityInfo.SCREEN_ORIENTATION_USER
                    || saved == android.content.pm.ActivityInfo.SCREEN_ORIENTATION_FULL_USER
                    || saved == android.content.pm.ActivityInfo.SCREEN_ORIENTATION_SENSOR
                    || saved == android.content.pm.ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR;
            if (!automatic) {
                setRequestedOrientation(saved);
                return;
            }
            int fixed;
            switch (savedRotation) {
                case android.view.Surface.ROTATION_90: fixed = android.content.pm.ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE; break;
                case android.view.Surface.ROTATION_180: fixed = android.content.pm.ActivityInfo.SCREEN_ORIENTATION_REVERSE_PORTRAIT; break;
                case android.view.Surface.ROTATION_270: fixed = android.content.pm.ActivityInfo.SCREEN_ORIENTATION_REVERSE_LANDSCAPE; break;
                default: fixed = android.content.pm.ActivityInfo.SCREEN_ORIENTATION_PORTRAIT; break;
            }
            setRequestedOrientation(fixed);
            getWindow().getDecorView().postDelayed(releaseToSensor, 1200);
            if (saved != android.content.pm.ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED) {
                // Re-apply the saved automatic mode (not plain unspecified) after the turn.
                getWindow().getDecorView().postDelayed(() -> {
                    if (!orientationLocked) setRequestedOrientation(saved);
                }, 1300);
            }
        });
    }

    /** Send the app to the background (called by the native side). */
    public void sendToBackground() {
        runOnUiThread(() -> moveTaskToBack(true));
    }

    /**
     * The activity is going away. winit's event loop cannot be created a
     * second time in this process, so end the process: the state was saved
     * by onStop, and the next launch starts fresh. EXIT_SELF with status 0
     * is not reported as a crash.
     */
    @Override
    protected void onDestroy() {
        super.onDestroy();
        if (!isChangingConfigurations()) {
            System.exit(0);
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(new Intent(this, getClass()).setAction(Intent.ACTION_MAIN));
        forwardLink(intent);
    }

    private void forwardLink(Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())
                || (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return;
        Uri uri = intent.getData();
        if (uri == null) return;
        uri = uri.normalizeScheme();
        String scheme = uri.getScheme();
        if (!("http".equals(scheme) || "https".equals(scheme)) || !uri.isHierarchical()
                || uri.getHost() == null || uri.getHost().isEmpty()) return;
        String link = uri.toString();
        if (link.length() > 65536) return;
        synchronized (launchLinks) {
            if (!linksReady) {
                if (launchLinks.size() < 16) launchLinks.addLast(link);
                return;
            }
        }
        nativeIntent(link);
    }

    // Called once after RegisterNatives. A link belongs to either this
    // startup queue or the live JNI callback, even during cold startup.
    public final String takeLaunchUrl() {
        synchronized (launchLinks) {
            String first = launchLinks.pollFirst();
            while (!launchLinks.isEmpty()) nativeIntent(launchLinks.removeFirst());
            linksReady = true;
            return first;
        }
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        try {
            // Its event loop ignores the wake-ups of the native side while
            // the activity is paused, but not the callbacks of the system.
            if (nativeTrim(level)) super.onLowMemory();
        } catch (UnsatisfiedLinkError e) {
            // Native side not registered yet.
        }
    }

    // ---------------------------------------------------------------- downloads
    //
    // Called from the native side on instance methods of the activity (a
    // native thread cannot FindClass app classes). The browser downloads into
    // its private storage; publishDownload() then copies the finished file
    // into the public Downloads folder.

    private static final String CHANNEL = "downloads";
    private static final int REQ_STORAGE = 4101;
    private static final int REQ_NOTIFY = 4102;
    private long lastProgressMs = 0;
    /** Counted down when the user answers the storage permission prompt (Android 8-9). */
    private volatile CountDownLatch storageAnswer = null;

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == REQ_STORAGE) {
            CountDownLatch latch = storageAnswer;
            if (latch != null) {
                latch.countDown();
            }
        }
    }

    private void ensureChannel() {
        if (Build.VERSION.SDK_INT >= 26) {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm.getNotificationChannel(CHANNEL) == null) {
                nm.createNotificationChannel(new NotificationChannel(CHANNEL, "Downloads", NotificationManager.IMPORTANCE_LOW));
            }
        }
    }

    /** Android 8-9 mount the public storage for an app that may read it: writing needs both. */
    private static final String[] STORAGE = {Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.WRITE_EXTERNAL_STORAGE};

    private boolean hasStoragePermission() {
        if (Build.VERSION.SDK_INT >= 29) {
            return true;
        }
        for (String permission : STORAGE) {
            if (checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) {
                return false;
            }
        }
        return true;
    }

    /** Private downloads only need the legacy storage permission. */
    public void prepareDownloads(boolean privateWindow) {
        if (privateWindow && (Build.VERSION.SDK_INT >= 29 || hasStoragePermission())) return;
        if (Build.VERSION.SDK_INT <= 28 && !hasStoragePermission()) {
            // publishDownload() waits for the answer instead of falling back at once.
            storageAnswer = new CountDownLatch(1);
        }
        runOnUiThread(() -> {
            try {
                if (!privateWindow) ensureChannel();
                if (Build.VERSION.SDK_INT <= 28 && !hasStoragePermission()) {
                    requestPermissions(STORAGE, REQ_STORAGE);
                } else if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission("android.permission.POST_NOTIFICATIONS") != PackageManager.PERMISSION_GRANTED) {
                    requestPermissions(new String[] {"android.permission.POST_NOTIFICATIONS"}, REQ_NOTIFY);
                }
            } catch (RuntimeException e) {
                // No permission prompt: downloads still work.
            }
        });
    }

    private Notification.Builder builder() {
        ensureChannel();
        return Build.VERSION.SDK_INT >= 26 ? new Notification.Builder(this, CHANNEL) : new Notification.Builder(this);
    }

    private void post(int id, Notification n) {
        try {
            ((NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE)).notify(id, n);
        } catch (RuntimeException e) {
            // Notifications refused: the download itself is unaffected.
        }
    }

    /** Progress notification, at most about twice a second (total <= 0: unknown). */
    public void downloadProgress(int id, String name, long done, long total) {
        long now = System.currentTimeMillis();
        if (now - lastProgressMs < 500) {
            return;
        }
        lastProgressMs = now;
        Notification.Builder b = builder().setSmallIcon(android.R.drawable.stat_sys_download).setContentTitle(name).setOngoing(true).setOnlyAlertOnce(true);
        if (total > 0) {
            b.setProgress(1000, (int) Math.min(1000L, done * 1000L / total), false);
            b.setContentText((int) Math.min(100L, done * 100L / total) + "%");
        } else {
            b.setProgress(0, 0, true);
        }
        post(id, b.build());
    }

    public void downloadCancel(int id) {
        try {
            ((NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE)).cancel(id);
        } catch (RuntimeException e) {
            // Ignore.
        }
    }

    private static String mimeFor(String name) {
        int dot = name.lastIndexOf('.');
        String ext = dot >= 0 ? name.substring(dot + 1).toLowerCase(Locale.ROOT) : "";
        String mime = ext.isEmpty() ? null : MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
        return mime != null ? mime : "application/octet-stream";
    }

    private static void copy(InputStream in, OutputStream out) throws java.io.IOException {
        byte[] buf = new byte[64 * 1024];
        int n;
        while ((n = in.read(buf)) > 0) {
            out.write(buf, 0, n);
        }
        out.flush();
    }

    /**
     * Copy the finished private file to the public Downloads folder and
     * replace the progress notification with "Download complete". Returns
     * "uri\nlocation" ("location" is "Downloads folder", or the fallback
     * folder when storage access was refused; uri is empty when the file
     * cannot be opened from outside) or "!message" on failure. Blocking:
     * call from a worker thread.
     */
    public String publishDownload(int id, String path, String name, boolean privateWindow) {
        File src = new File(path);
        String mime = mimeFor(name);
        String uri = "";
        String location = "Downloads folder";
        String finalName = name;
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                ContentValues v = new ContentValues();
                v.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
                v.put(MediaStore.MediaColumns.MIME_TYPE, mime);
                v.put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS);
                v.put(MediaStore.MediaColumns.IS_PENDING, 1);
                Uri target = getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, v);
                if (target == null) {
                    return "!MediaStore refused the file";
                }
                try (InputStream in = new FileInputStream(src); OutputStream out = getContentResolver().openOutputStream(target)) {
                    copy(in, out);
                } catch (java.io.IOException | RuntimeException e) {
                    getContentResolver().delete(target, null, null);
                    throw e;
                }
                ContentValues done = new ContentValues();
                done.put(MediaStore.MediaColumns.IS_PENDING, 0);
                getContentResolver().update(target, done, null, null);
                try (Cursor c = getContentResolver().query(target, new String[] {MediaStore.MediaColumns.DISPLAY_NAME}, null, null, null)) {
                    if (c != null && c.moveToFirst() && c.getString(0) != null) {
                        finalName = c.getString(0);
                    }
                }
                uri = target.toString();
            } else {
                boolean allowed = awaitStoragePermission();
                File dst = null;
                if (allowed) {
                    try {
                        dst = copyInto(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), src, name);
                    } catch (java.io.IOException e) {
                        // The public folder cannot be written: as without the permission.
                    }
                }
                if (dst != null) {
                    final String[] scanned = {""};
                    final CountDownLatch latch = new CountDownLatch(1);
                    MediaScannerConnection.scanFile(this, new String[] {dst.getAbsolutePath()}, new String[] {mime}, (p, u) -> {
                        if (u != null) {
                            scanned[0] = u.toString();
                        }
                        latch.countDown();
                    });
                    latch.await(4, TimeUnit.SECONDS);
                    uri = scanned[0];
                } else if (privateWindow) {
                    // Only the public folder was approved. Do not silently leave
                    // another copy in the app's permanent directory.
                    return allowed ? "!The public folder cannot be written" : "!Storage permission refused";
                } else {
                    // Keep the file in the app's own external folder, which
                    // needs no permission.
                    File base = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
                    dst = copyInto(base != null ? base : getFilesDir(), src, name);
                    location = dst.getParent() + (allowed ? " (the public folder cannot be written)" : " (storage permission refused)");
                }
                finalName = dst.getName();
            }
        } catch (Exception e) {
            return "!" + e;
        }
        src.delete();
        if (privateWindow) return uri + "\n" + location;
        Notification.Builder b = builder().setSmallIcon(android.R.drawable.stat_sys_download_done).setContentTitle(finalName).setContentText("Download complete").setAutoCancel(true);
        if (!uri.isEmpty()) {
            Intent view = new Intent(Intent.ACTION_VIEW).setDataAndType(Uri.parse(uri), mime).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
            int flags = PendingIntent.FLAG_UPDATE_CURRENT | (Build.VERSION.SDK_INT >= 23 ? PendingIntent.FLAG_IMMUTABLE : 0);
            b.setContentIntent(PendingIntent.getActivity(this, id, view, flags));
        }
        b.setOngoing(false).setProgress(0, 0, false);
        post(id, b.build());
        return uri + "\n" + location;
    }

    /** Android 8-9: true when public storage may be written, waiting for a pending prompt. */
    private boolean awaitStoragePermission() throws InterruptedException {
        CountDownLatch latch = storageAnswer;
        if (!hasStoragePermission() && latch != null) {
            latch.await(120, TimeUnit.SECONDS);
        }
        return hasStoragePermission();
    }

    /** Copy `src` to a free name in `dir`; nothing is left there when it fails. */
    private static File copyInto(File dir, File src, String name) throws java.io.IOException {
        dir.mkdirs();
        File dst = uniqueFile(dir, name);
        try (InputStream in = new FileInputStream(src); OutputStream out = new FileOutputStream(dst)) {
            copy(in, out);
        } catch (java.io.IOException e) {
            dst.delete();
            throw e;
        }
        return dst;
    }

    private static File uniqueFile(File dir, String name) {
        File f = new File(dir, name);
        if (!f.exists()) {
            return f;
        }
        int dot = name.lastIndexOf('.');
        String stem = dot > 0 ? name.substring(0, dot) : name;
        String ext = dot > 0 ? name.substring(dot) : "";
        for (int i = 1; i < 10000; i++) {
            f = new File(dir, stem + " (" + i + ")" + ext);
            if (!f.exists()) {
                return f;
            }
        }
        return new File(dir, stem + "-" + System.currentTimeMillis() + ext);
    }

    /** about:downloads "open": ACTION_VIEW of the published content URI. */
    public boolean openUri(String uri, String name) {
        try {
            Intent view = new Intent(Intent.ACTION_VIEW).setDataAndType(Uri.parse(uri), mimeFor(name)).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(view);
            return true;
        } catch (ActivityNotFoundException | SecurityException e) {
            return false;
        }
    }

    /** about:downloads "show in folder": the system Downloads screen. */
    public boolean showDownloads() {
        try {
            startActivity(new Intent(android.app.DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            return true;
        } catch (ActivityNotFoundException e) {
            return false;
        }
    }

    // -------------------------------------------------------------------- share

    /** The system share sheet for a page or link. */
    public void shareText(String subject, String text) {
        runOnUiThread(() -> {
            Intent send = new Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text);
            if (subject != null && !subject.isEmpty()) {
                send.putExtra(Intent.EXTRA_SUBJECT, subject);
            }
            startActivity(Intent.createChooser(send, "Share"));
        });
    }

    /** Let the user open the page in another browser or app. */
    public void openWith(String url) {
        runOnUiThread(() -> {
            try {
                Intent view = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
                Intent chooser = Intent.createChooser(view, "Open with");
                // Not offered back to ourselves (API 24+; minSdk is 26).
                chooser.putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, new android.content.ComponentName[] {new android.content.ComponentName(this, getClass())});
                startActivity(chooser);
            } catch (ActivityNotFoundException e) {
                // No app handles it.
            }
        });
    }

    /**
     * Open {@code url} in the user's default browser. When there is no
     * default, or it is this app or the system resolver, fall back to the
     * {@link #openWith} chooser (which excludes this app).
     */
    public void openInDefaultBrowser(String url) {
        runOnUiThread(() -> {
            try {
                Intent view = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
                view.addCategory(Intent.CATEGORY_BROWSABLE);
                view.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                android.content.pm.ResolveInfo ri = getPackageManager().resolveActivity(view, android.content.pm.PackageManager.MATCH_DEFAULT_ONLY);
                if (ri != null && ri.activityInfo != null) {
                    String pkg = ri.activityInfo.packageName;
                    String name = ri.activityInfo.name == null ? "" : ri.activityInfo.name;
                    if (pkg != null && !pkg.equals(getPackageName()) && !pkg.equals("android") && !name.contains("ResolverActivity")) {
                        view.setPackage(pkg);
                        startActivity(view);
                        return;
                    }
                }
            } catch (RuntimeException e) {
                // Fall through to the chooser.
            }
            openWith(url);
        });
    }

    // ----------------------------------------------------------- links to apps
    //
    // The address comes from a web page. What is done with it is decided in
    // the native app_links module; here it is read, cleaned and started.

    private static final String FALLBACK_URL = "browser_fallback_url";
    /** Intent.FLAG_ACTIVITY_REQUIRE_NON_BROWSER (API 30). */
    private static final int REQUIRE_NON_BROWSER = 0x00000400;
    /** Schemes declared under queries in the manifest: a null answer means nobody. */
    private static final java.util.Set<String> VISIBLE = new java.util.HashSet<>(java.util.Arrays.asList(
            "http", "https", "mailto", "tel", "sms", "smsto", "geo", "market"));
    private static final java.util.Set<String> REFUSED = new java.util.HashSet<>(java.util.Arrays.asList(
            "file", "content", "javascript", "data", "about", "blob", "rabbithole", "jar", "filesystem",
            "view-source", "chrome", "resource", "android-app", "intent"));

    private static String schemeOf(Intent intent) {
        String scheme = intent.getData() == null ? null : intent.getData().getScheme();
        return scheme == null ? "" : scheme.toLowerCase(Locale.ROOT);
    }

    /** What the page may ask for, with every part it must not choose taken out. Null: refused. */
    private Intent cleanLink(String url) {
        Intent intent;
        try {
            intent = Intent.parseUri(url, Intent.URI_INTENT_SCHEME);
            intent.setComponent(null);
            intent.setSelector(null);
            intent.setClipData(null);
            intent.setSourceBounds(null);
            intent.addCategory(Intent.CATEGORY_BROWSABLE);
            // Replaces all flags, those that grant access to URIs included.
            intent.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            // The other extras are the primitive values parseUri makes. Who
            // sends the link is not for the page to say.
            intent.removeExtra(FALLBACK_URL);
            intent.removeExtra(Intent.EXTRA_REFERRER);
            intent.removeExtra(Intent.EXTRA_REFERRER_NAME);
        } catch (java.net.URISyntaxException | RuntimeException e) {
            return null;
        }
        if (REFUSED.contains(schemeOf(intent))) return null;
        // A web address without a named app: a browser is not another app.
        if (Build.VERSION.SDK_INT >= 30 && isWebWithoutPackage(intent)) intent.addFlags(REQUIRE_NON_BROWSER);
        return intent;
    }

    private static boolean isWebWithoutPackage(Intent intent) {
        String scheme = schemeOf(intent);
        return intent.getPackage() == null && ("http".equals(scheme) || "https".equals(scheme));
    }

    private static String line(String text) {
        return text == null || text.indexOf('\n') >= 0 || text.indexOf('\r') >= 0 ? "" : text;
    }

    /**
     * Read a link and start nothing. Seven lines: scheme, web address,
     * package, "ours", fallback address, handler (nobody, one, unknown) and
     * its name. Null when the link is refused. Any thread.
     */
    public final String describeLink(String url) {
        Intent intent = cleanLink(url);
        if (intent == null) return null;
        String scheme = schemeOf(intent);
        String pkg = intent.getPackage();
        if (pkg != null && line(pkg).isEmpty()) return null;
        boolean ours = getPackageName().equals(pkg);
        String fallback = null;
        try {
            fallback = Intent.parseUri(url, Intent.URI_INTENT_SCHEME).getStringExtra(FALLBACK_URL);
        } catch (java.net.URISyntaxException | RuntimeException e) {
            // Without one.
        }
        String handler = "unknown";
        String name = "";
        try {
            PackageManager pm = getPackageManager();
            android.content.pm.ResolveInfo found = pm.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY);
            if (found == null || found.activityInfo == null) {
                boolean told = Build.VERSION.SDK_INT < 30
                        || pkg == null && Intent.ACTION_VIEW.equals(intent.getAction()) && VISIBLE.contains(scheme);
                if (told) handler = "nobody";
            } else if (getPackageName().equals(found.activityInfo.packageName)) {
                handler = "nobody";
            } else if (Build.VERSION.SDK_INT < 30 && isWebWithoutPackage(intent)) {
                handler = "nobody";
            } else {
                String activity = found.activityInfo.name == null ? "" : found.activityInfo.name;
                if (!"android".equals(found.activityInfo.packageName) && !activity.contains("ResolverActivity")) {
                    handler = "one";
                    name = String.valueOf(pm.getApplicationLabel(found.activityInfo.applicationInfo));
                }
            }
        } catch (RuntimeException e) {
            // The name stays unknown.
        }
        String web = "http".equals(scheme) || "https".equals(scheme) ? intent.getDataString() : "";
        return scheme + "\n" + line(web) + "\n" + line(pkg) + "\n" + (ours ? "ours" : "") + "\n"
                + line(fallback) + "\n" + handler + "\n" + line(name);
    }

    /** Start the app of a link the user said yes to: 0 started, 1 nobody takes it, 2 refused. Any thread. */
    public final int startLink(String url) {
        Intent intent = cleanLink(url);
        if (intent == null) return 2;
        if (getPackageName().equals(intent.getPackage())) return 2;
        if (Build.VERSION.SDK_INT < 30 && isWebWithoutPackage(intent)) return 1;
        try {
            android.content.pm.ResolveInfo found =
                    getPackageManager().resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY);
            if (found != null && found.activityInfo != null
                    && getPackageName().equals(found.activityInfo.packageName)) return 1;
            startActivity(intent);
            return 0;
        } catch (ActivityNotFoundException e) {
            return 1;
        } catch (RuntimeException e) {
            // Not exported, a permission the page may not use, or too large.
            return 2;
        }
    }

    /**
     * Ask the launcher to pin a shortcut that opens {@code url} in this app
     * (API 26+). The icon is given as ARGB pixels. Returns false when the
     * launcher cannot pin shortcuts.
     */
    public boolean pinShortcut(String id, String label, String url, int[] argbPixels, int w, int h) {
        runOnUiThread(() -> {
            try {
                android.content.pm.ShortcutManager sm = getSystemService(android.content.pm.ShortcutManager.class);
                if (sm == null || !sm.isRequestPinShortcutSupported()) {
                    return;
                }
                android.graphics.Bitmap bmp = android.graphics.Bitmap.createBitmap(argbPixels, w, h, android.graphics.Bitmap.Config.ARGB_8888);
                Intent open = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
                open.setClass(this, getClass());
                android.content.pm.ShortcutInfo info = new android.content.pm.ShortcutInfo.Builder(this, id)
                    .setShortLabel(label)
                    .setLongLabel(label)
                    .setIcon(android.graphics.drawable.Icon.createWithBitmap(bmp))
                    .setIntent(open)
                    .build();
                sm.requestPinShortcut(info, null);
            } catch (RuntimeException e) {
                // The launcher refused; nothing to show.
            }
        });
        return true;
    }

    /** Whether the launcher can pin shortcuts (API 26+). */
    public boolean canPinShortcut() {
        try {
            android.content.pm.ShortcutManager sm = getSystemService(android.content.pm.ShortcutManager.class);
            return sm != null && sm.isRequestPinShortcutSupported();
        } catch (RuntimeException e) {
            return false;
        }
    }
}
