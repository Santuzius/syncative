package io.github.santuzius.syncative;

import android.app.Notification;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.graphics.drawable.Icon;
import android.os.BatteryManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.Log;

import java.io.File;

/** Keeps the process, and with it the sync engine, alive while Syncative is not on screen. Its silent notification shows the sync status. Started by the engine itself and after a reboot. */
public class SyncService extends Service {
    private static final int NOTIFICATION_ID = 1;
    /** Sent to the service by the notification's "Sync all now". */
    private static final String ACTION_SYNC_ALL = "io.github.santuzius.syncative.SYNC_ALL";
    /** Sent by the notification's "Pause all now" and "Resume all now". */
    private static final String ACTION_PAUSE_ALL = "io.github.santuzius.syncative.PAUSE_ALL";
    private static final String ACTION_RESUME_ALL = "io.github.santuzius.syncative.RESUME_ALL";

    private static volatile SyncService running;
    private static volatile String status = "Starting…";
    private static volatile long statusSince;
    private static volatile boolean allPaused;

    /** Starts the sync engine without a GUI, unless it already runs. */
    static native void nativeStartEngine();
    /** Starts a sync pass for every remote that can have one. */
    static native void nativeSyncAll();
    /** Switches automatic sync off (`paused`) or on for every remote. */
    static native void nativeSetAllPaused(boolean paused);

    /** The power mode syncs less often depending on these. */
    static native void nativeConditions(boolean screenOff, boolean charging, boolean batterySaver);

    /** Screen on/off can only be received by a receiver registered at runtime. */
    private final BroadcastReceiver conditionsReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            reportConditions(intent.getAction());
        }
    };

    /** `action`: the broadcast that changed something, null for none. */
    private void reportConditions(String action) {
        PowerManager power = getSystemService(PowerManager.class);
        boolean charging;
        if (Intent.ACTION_POWER_CONNECTED.equals(action) || Intent.ACTION_POWER_DISCONNECTED.equals(action)) {
            // The sticky battery broadcast may still tell the old state.
            charging = Intent.ACTION_POWER_CONNECTED.equals(action);
        } else {
            Intent battery = registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
            charging = battery != null && battery.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) != 0;
        }
        nativeConditions(!power.isInteractive(), charging, power.isPowerSaveMode());
    }

    /** Shows `text` as the sync status, with `sinceMillis` (0 for none) as its age, starting the service if needed and allowed. `paused`: every remote is paused, so the notification offers "Resume all now". */
    static void show(Context context, String text, long sinceMillis, boolean paused) {
        status = text;
        statusSince = sinceMillis;
        allPaused = paused;
        SyncService service = running;
        if (service != null) {
            context.getSystemService(NotificationManager.class).notify(NOTIFICATION_ID, service.notification());
        } else if (!backgroundOff(context)) {
            start(context);
        }
    }

    /** The user turned off "Run in background": Syncative syncs only while it is open. The switch src/services/preferences/power.rs writes: $XDG_DATA_HOME/syncative/background-off. */
    static boolean backgroundOff(Context context) {
        return new File(context.getFilesDir(), "syncative/background-off").exists();
    }

    static void start(Context context) {
        try {
            context.startForegroundService(new Intent(context, SyncService.class));
        } catch (IllegalStateException e) {
            // Android 12+ refuses while the app is in the background, apart from exemptions such as boot; the next status change from the foreground starts it.
            Log.w(Bridge.TAG, "could not start the sync service", e);
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        running = this;
        reportConditions(null);
        IntentFilter filter = new IntentFilter(Intent.ACTION_SCREEN_OFF);
        filter.addAction(Intent.ACTION_SCREEN_ON);
        filter.addAction(Intent.ACTION_POWER_CONNECTED);
        filter.addAction(Intent.ACTION_POWER_DISCONNECTED);
        filter.addAction(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED);
        registerReceiver(conditionsReceiver, filter);
        nativeStartEngine();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent == null ? null : intent.getAction();
        if (ACTION_SYNC_ALL.equals(action)) {
            nativeSyncAll();
        } else if (ACTION_PAUSE_ALL.equals(action) || ACTION_RESUME_ALL.equals(action)) {
            nativeSetAllPaused(ACTION_PAUSE_ALL.equals(action));
        }
        Notification notification = notification();
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        } else {
            startForeground(NOTIFICATION_ID, notification);
        }
        // Should Android stop the process, it restarts the service, and with it syncing.
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        unregisterReceiver(conditionsReceiver);
        running = null;
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    /** A button of the notification that sends `action` to the service. */
    private Notification.Action action(String label, String action) {
        PendingIntent intent = PendingIntent.getService(this, 0, new Intent(this, SyncService.class).setAction(action), PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(Icon.createWithResource(this, R.drawable.ic_notification), label, intent).build();
    }

    private Notification notification() {
        Bridge.createChannels(this);
        Notification.Builder builder = new Notification.Builder(this, Bridge.CHANNEL_SYNC)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(status)
                .setContentIntent(Bridge.openApp(this))
                .setOngoing(true)
                .setWhen(statusSince)
                .setShowWhen(statusSince != 0)
                .setCategory(Notification.CATEGORY_SERVICE);
        if (allPaused) {
            builder.addAction(action("Resume all now", ACTION_RESUME_ALL));
        } else {
            builder.addAction(action("Sync all now", ACTION_SYNC_ALL)).addAction(action("Pause all now", ACTION_PAUSE_ALL));
        }
        return builder.build();
    }
}
