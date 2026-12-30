package io.github.santuzius.syncative;

import android.Manifest;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.os.PowerManager;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Log;
import android.widget.Toast;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.ref.WeakReference;
import java.security.KeyStore;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Static helpers the native library calls (src/infrastructure/android/ in the repository): notifications, the sync service, the folder picker, shared files, the Keystore and whether the network is metered.
 *
 * They run on whatever native thread calls them; UI work is posted to the activity's UI thread.
 */
public final class Bridge {
    static final String TAG = "syncative";
    static final int PICK_FOLDER = 1;
    private static final int ASK_STORAGE = 2;
    static final int SAVE_DOCUMENT = 4;
    static final int OPEN_DOCUMENT = 5;
    /** Folder in the cache with the copies of shared files, one sub-folder per share. */
    static final String SHARED_DIR = "shared";
    static final String CHANNEL_SYNC = "sync";
    private static final String CHANNEL_PROBLEMS = "problems";
    private static final String KEY_ALIAS = "syncative-secrets";
    private static final int IV_LENGTH = 12;

    /** A long pass ends with this, should the engine never say it ended. */
    private static final long WAKE_LOCK_TIMEOUT_MS = 60 * 60 * 1000;

    private static WeakReference<Activity> activity = new WeakReference<>(null);
    /** What {@link #saveDocument} writes once the user chose where. */
    private static byte[] pendingSave;
    private static PowerManager.WakeLock wakeLock;

    private Bridge() {}

    /** Answers {@link #saveDocument} and {@link #openDocument}: `error` when something went wrong, else `data` null when cancelled, the file's bytes after opening, empty after saving. */
    static native void nativeDocumentDone(byte[] data, String error);

    /** The picked folder's path, or null when cancelled or when it has none. Answers {@link #pickFolder}. */
    static native void nativeFolderPicked(String path);

    /** Whether the default network is metered; reported by {@link #watchNetwork}. */
    static native void nativeMetered(boolean metered);

    /** Whether the device has a default network that reaches the internet; reported by {@link #watchNetwork}. */
    static native void nativeOnline(boolean online);

    /** The default network switched, e.g. from Wi-Fi to mobile data; reported by {@link #watchNetwork}. */
    static native void nativeNetworkChanged();

    /** Networks that reach the internet without a VPN; see {@link #watchNetwork}. */
    private static final Set<Network> physicalNetworks = new HashSet<>();

    /** Reports whether there is a network and whether it is metered, right away and on every change, and when it switches to another network, for as long as the process lives. Without a network the last answer about metering stands; the next network reports itself. */
    static void watchNetwork(Context context) {
        ConnectivityManager connectivity = context.getSystemService(ConnectivityManager.class);
        // Online means a Wi-Fi, mobile or other network below any VPN: a VPN such as RethinkDNS stays the default network after Wi-Fi and mobile data are gone. Not whether Android validated the network: some never are, e.g. behind a firewall that blocks Android's check, and a network wrongly taken for offline would stop syncing. Failed connections show as Offline anyway.
        synchronized (physicalNetworks) {
            for (Network network : connectivity.getAllNetworks()) {
                NetworkCapabilities capabilities = connectivity.getNetworkCapabilities(network);
                if (capabilities != null && capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) && !capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) {
                    physicalNetworks.add(network);
                }
            }
            nativeOnline(!physicalNetworks.isEmpty());
        }
        // A request leaves out VPNs unless it asks for them.
        NetworkRequest internet = new NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build();
        connectivity.registerNetworkCallback(internet, new ConnectivityManager.NetworkCallback() {
            @Override
            public void onAvailable(Network network) {
                synchronized (physicalNetworks) {
                    physicalNetworks.add(network);
                    nativeOnline(true);
                }
            }

            @Override
            public void onLost(Network network) {
                synchronized (physicalNetworks) {
                    physicalNetworks.remove(network);
                    nativeOnline(!physicalNetworks.isEmpty());
                }
            }
        });
        // A network lost between the first look and registering would never be reported as lost.
        synchronized (physicalNetworks) {
            physicalNetworks.removeIf(network -> connectivity.getNetworkCapabilities(network) == null);
            nativeOnline(!physicalNetworks.isEmpty());
        }
        connectivity.registerDefaultNetworkCallback(new ConnectivityManager.NetworkCallback() {
            private String current;

            @Override
            public void onCapabilitiesChanged(Network network, NetworkCapabilities capabilities) {
                // Android 11+ marks networks unmetered for a while, e.g. 5G on an unlimited plan.
                boolean unmetered = capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                        || (Build.VERSION.SDK_INT >= 30 && capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_TEMPORARILY_NOT_METERED));
                nativeMetered(!unmetered);
                // Behind a VPN the default network stays the same while Wi-Fi and mobile data take turns below it; its capabilities carry their transports, though. The first network is the one Syncative started on; nothing was cut off yet.
                String now = network + (capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ? " wifi" : "")
                        + (capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) ? " cellular" : "")
                        + (capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) ? " ethernet" : "");
                if (current != null && !current.equals(now)) {
                    nativeNetworkChanged();
                }
                current = now;
            }
        });
    }

    static void setActivity(Activity current) {
        activity = new WeakReference<>(current);
    }

    static void clearActivity(Activity destroyed) {
        if (activity.get() == destroyed) {
            activity = new WeakReference<>(null);
        }
    }

    // Notifications ---------------------------------------------------------

    static void createChannels(Context context) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        // Minimal importance: the status sits silently in the shade without an icon in the status bar.
        manager.createNotificationChannel(new NotificationChannel(CHANNEL_SYNC, "Sync status", NotificationManager.IMPORTANCE_MIN));
        manager.createNotificationChannel(new NotificationChannel(CHANNEL_PROBLEMS, "Problems", NotificationManager.IMPORTANCE_DEFAULT));
    }

    /** Opens Syncative, or brings it back to the front. */
    static PendingIntent openApp(Context context) {
        Intent intent = new Intent(context, SyncativeActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE);
    }

    /** A notification about something the user has to do, e.g. sign in again. The same text replaces its earlier notification. */
    /** The network drives changed: apps showing them through {@link NetworkDriveProvider} read them again. */
    public static void networkDrivesChanged(Context context) {
        context.getContentResolver().notifyChange(DocumentsContract.buildRootsUri(NetworkDriveProvider.AUTHORITY), null);
    }

    public static void notify(Context context, String title, String text) {
        createChannels(context);
        Notification notification = new Notification.Builder(context, CHANNEL_PROBLEMS)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setContentText(text)
                .setStyle(new Notification.BigTextStyle().bigText(text))
                .setContentIntent(openApp(context))
                .setAutoCancel(true)
                .build();
        context.getSystemService(NotificationManager.class).notify(text.hashCode(), notification);
    }

    /** The one-line sync status: starts the sync service with it, or updates the service's notification. `sinceMillis` (0 for none) is shown as the status's age; with `allPaused` the notification offers "Resume all now". */
    public static void showSyncStatus(Context context, String text, long sinceMillis, boolean allPaused) {
        SyncService.show(context, text, sinceMillis, allPaused);
    }

    /** Starts the sync service, or stops it, after "Run in background" was switched. */
    public static void runInBackground(Context context, boolean on) {
        if (on) {
            SyncService.start(context);
        } else {
            context.stopService(new Intent(context, SyncService.class));
        }
    }

    /** Keeps the CPU running while a sync pass runs, so it finishes with the screen off; Android would otherwise suspend it halfway. */
    public static synchronized void keepAwake(Context context, boolean awake) {
        if (wakeLock == null) {
            wakeLock = context.getSystemService(PowerManager.class).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "syncative:sync");
            wakeLock.setReferenceCounted(false);
        }
        if (awake) {
            wakeLock.acquire(WAKE_LOCK_TIMEOUT_MS);
        } else if (wakeLock.isHeld()) {
            wakeLock.release();
        }
    }

    /** Opens a link in the default browser. */
    public static void openUrl(Context context, String url) {
        try {
            context.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        } catch (ActivityNotFoundException e) {
            Log.w(TAG, "no app opens " + url, e);
        }
    }

    /** Whether Android leaves Syncative out of battery optimization, so it is neither frozen nor cut off from the network in the background. */
    public static boolean ignoresBatteryOptimizations(Context context) {
        return context.getSystemService(PowerManager.class).isIgnoringBatteryOptimizations(context.getPackageName());
    }

    /** Asks whether Syncative may always run in the background; where that dialog is missing, opens the list of optimized apps. */
    public static void askToIgnoreBatteryOptimizations(Context context) {
        try {
            context.startActivity(new Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:" + context.getPackageName())).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        } catch (ActivityNotFoundException e) {
            try {
                context.startActivity(new Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            } catch (ActivityNotFoundException e2) {
                Log.w(TAG, "no battery optimization settings", e2);
            }
        }
    }

    /** Shows the network drive `root` in the file manager. */
    public static void openNetworkDrive(Context context, int root) {
        // The Files app opens a provider's root from its root URI (a document URI of another app's provider it opens at its default place). Other apps also take root URIs, so the Files app is asked by name. It is the app with Android's folder picker, where it outranks all others; for showing folders, another file manager makes Android answer with its app chooser.
        Uri folder = DocumentsContract.buildRootUri(NetworkDriveProvider.AUTHORITY, String.valueOf(root));
        Intent intent = new Intent(Intent.ACTION_VIEW).setDataAndType(folder, DocumentsContract.Root.MIME_TYPE_ITEM).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        android.content.pm.ResolveInfo files = context.getPackageManager().resolveActivity(new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), 0);
        if (files != null && files.activityInfo != null) {
            intent.setPackage(files.activityInfo.packageName);
        }
        try {
            context.startActivity(intent);
        } catch (ActivityNotFoundException | SecurityException e) {
            Log.w(TAG, "no app shows " + folder, e);
        }
    }

    /** Shows a folder in shared storage in the file manager: its document in the external storage provider, the reverse of {@link #treeToPath}. */
    public static void openFolder(Context context, String path) {
        String primary = Environment.getExternalStorageDirectory().getPath();
        String id;
        if (path.equals(primary) || path.startsWith(primary + "/")) {
            id = "primary:" + path.substring(Math.min(path.length(), primary.length() + 1));
        } else if (path.startsWith("/storage/")) {
            String rest = path.substring("/storage/".length());
            int slash = rest.indexOf('/');
            id = slash < 0 ? rest + ":" : rest.substring(0, slash) + ":" + rest.substring(slash + 1);
        } else {
            Log.w(TAG, "not in shared storage: " + path);
            return;
        }
        Uri folder = DocumentsContract.buildDocumentUri("com.android.externalstorage.documents", id);
        Intent intent = new Intent(Intent.ACTION_VIEW).setDataAndType(folder, DocumentsContract.Document.MIME_TYPE_DIR).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            context.startActivity(intent);
        } catch (ActivityNotFoundException | SecurityException e) {
            Log.w(TAG, "no app shows " + folder, e);
        }
    }

    // Saving and opening a file ---------------------------------------------

    /** Asks where to save `data`, suggesting `name`; the answer goes to {@link #nativeDocumentDone}. False when no activity is there to show the dialog. */
    public static boolean saveDocument(String name, byte[] data) {
        Activity current = activity.get();
        if (current == null) {
            return false;
        }
        pendingSave = data;
        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("application/json").putExtra(Intent.EXTRA_TITLE, name);
        startForDocument(current, intent, SAVE_DOCUMENT);
        return true;
    }

    /** Asks for a file to read; the answer goes to {@link #nativeDocumentDone}. False when no activity is there to show the dialog. */
    public static boolean openDocument() {
        Activity current = activity.get();
        if (current == null) {
            return false;
        }
        // Any type: file managers and cloud apps often don't label JSON as such.
        startForDocument(current, new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*"), OPEN_DOCUMENT);
        return true;
    }

    private static void startForDocument(Activity current, Intent intent, int requestCode) {
        current.runOnUiThread(() -> {
            try {
                current.startActivityForResult(intent, requestCode);
            } catch (ActivityNotFoundException e) {
                nativeDocumentDone(null, "No app on this device saves or opens files.");
            }
        });
    }

    /** The result of {@link #saveDocument} or {@link #openDocument}, from the activity. */
    static void documentChosen(Context context, int requestCode, Uri uri) {
        byte[] data = pendingSave;
        pendingSave = null;
        if (uri == null) {
            nativeDocumentDone(null, null);
            return;
        }
        // Off the UI thread: the file may live with a cloud app that takes its time.
        new Thread(() -> {
            try {
                if (requestCode == SAVE_DOCUMENT) {
                    try (OutputStream out = context.getContentResolver().openOutputStream(uri, "wt")) {
                        out.write(data);
                    }
                    nativeDocumentDone(new byte[0], null);
                } else {
                    try (InputStream in = context.getContentResolver().openInputStream(uri)) {
                        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
                        byte[] buffer = new byte[8192];
                        for (int n; (n = in.read(buffer)) > 0; ) {
                            bytes.write(buffer, 0, n);
                        }
                        nativeDocumentDone(bytes.toByteArray(), null);
                    }
                }
            } catch (Exception e) {
                Log.w(TAG, "could not use " + uri, e);
                nativeDocumentDone(null, String.valueOf(e.getMessage()));
            }
        }).start();
    }

    // Files shared from other apps -------------------------------------------

    /** A share arrived: its files are being copied to `folder`. */
    static native void nativeShareStarted(String folder, int count);

    /** The files of the share started with `folder` are copied there, as `paths`; `error` non-null when copying failed. */
    static native void nativeShareReady(String folder, String[] paths, String error);

    /** Takes a share ("Share" → Syncative in another app) and copies its files to the cache, as the permission to read them can end with the activity. False when `intent` is no share. Text and links have no file to save and are turned down. */
    @SuppressWarnings("deprecation")
    static boolean receiveShare(Activity activity, Intent intent) {
        String action = intent == null ? null : intent.getAction();
        if (!Intent.ACTION_SEND.equals(action) && !Intent.ACTION_SEND_MULTIPLE.equals(action)) {
            return false;
        }
        List<Uri> uris = new ArrayList<>();
        if (Intent.ACTION_SEND.equals(action)) {
            Uri uri = intent.getParcelableExtra(Intent.EXTRA_STREAM);
            if (uri != null) {
                uris.add(uri);
            }
        } else {
            ArrayList<Uri> list = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
            if (list != null) {
                uris.addAll(list);
            }
        }
        ClipData clip = intent.getClipData();
        if (uris.isEmpty() && clip != null) {
            for (int i = 0; i < clip.getItemCount(); i++) {
                if (clip.getItemAt(i).getUri() != null) {
                    uris.add(clip.getItemAt(i).getUri());
                }
            }
        }
        if (uris.isEmpty()) {
            Toast.makeText(activity, "Syncative saves shared files, not text or links.", Toast.LENGTH_LONG).show();
            return true;
        }
        Context context = activity.getApplicationContext();
        File folder = new File(new File(context.getCacheDir(), SHARED_DIR), String.valueOf(System.nanoTime()));
        nativeShareStarted(folder.getPath(), uris.size());
        // Off the UI thread: a video takes a while, and a cloud app may fetch the file first.
        new Thread(() -> {
            List<String> paths = new ArrayList<>();
            try {
                if (!folder.mkdirs()) {
                    throw new java.io.IOException("can't create " + folder);
                }
                for (Uri uri : uris) {
                    paths.add(copyShared(context, uri, folder).getPath());
                }
                nativeShareReady(folder.getPath(), paths.toArray(new String[0]), null);
            } catch (Exception e) {
                Log.w(TAG, "could not copy a shared file", e);
                nativeShareReady(folder.getPath(), paths.toArray(new String[0]), "Could not read the shared file: " + e.getMessage());
            }
        }).start();
        return true;
    }

    /** Copies `uri` into `folder` under its display name, a free one if two shared files have the same, and keeps its modification time where the provider tells it. */
    private static File copyShared(Context context, Uri uri, File folder) throws Exception {
        String name = null;
        long modified = 0;
        try (Cursor cursor = context.getContentResolver().query(uri, null, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                int nameColumn = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (nameColumn >= 0) {
                    name = cursor.getString(nameColumn);
                }
                int modifiedColumn = cursor.getColumnIndex(DocumentsContract.Document.COLUMN_LAST_MODIFIED);
                if (modifiedColumn >= 0 && !cursor.isNull(modifiedColumn)) {
                    modified = cursor.getLong(modifiedColumn);
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "no details for " + uri, e);
        }
        if (name == null || name.trim().isEmpty()) {
            name = uri.getLastPathSegment();
        }
        if (name == null || name.trim().isEmpty() || name.equals(".") || name.equals("..")) {
            name = "Shared file";
        }
        name = name.replace('/', '_');
        File file = new File(folder, name);
        for (int n = 1; file.exists(); n++) {
            int dot = name.lastIndexOf('.');
            file = new File(folder, dot > 0 ? name.substring(0, dot) + " (" + n + ")" + name.substring(dot) : name + " (" + n + ")");
        }
        try (InputStream in = context.getContentResolver().openInputStream(uri); OutputStream out = new FileOutputStream(file)) {
            if (in == null) {
                throw new java.io.IOException("no data in " + uri);
            }
            byte[] buffer = new byte[64 * 1024];
            for (int n; (n = in.read(buffer)) > 0; ) {
                out.write(buffer, 0, n);
            }
        }
        if (modified > 0) {
            file.setLastModified(modified);
        }
        return file;
    }

    /** Deletes `file` and, for a folder, everything in it. */
    static void deleteTree(File file) {
        File[] children = file.listFiles();
        if (children != null) {
            for (File child : children) {
                deleteTree(child);
            }
        }
        file.delete();
    }

    /** A short message at the bottom of the screen, e.g. that shared files are being saved. */
    public static void toast(Context context, String text) {
        new android.os.Handler(android.os.Looper.getMainLooper()).post(() -> Toast.makeText(context, text, Toast.LENGTH_SHORT).show());
    }

    /** Back to the app that shared: Syncative's task goes behind the one before it. */
    public static void returnToCaller() {
        Activity current = activity.get();
        if (current != null) {
            current.runOnUiThread(() -> current.moveTaskToBack(true));
        }
    }

    // Folder picker ---------------------------------------------------------

    /** Opens the system's folder picker; the answer goes to {@link #nativeFolderPicked}. Without access to shared storage it opens that setting instead and answers null. False when no activity is there to show it. */
    public static boolean pickFolder() {
        Activity current = activity.get();
        if (current == null) {
            return false;
        }
        current.runOnUiThread(() -> {
            if (!hasStorageAccess(current)) {
                askForStorageAccess(current);
                nativeFolderPicked(null);
                return;
            }
            try {
                current.startActivityForResult(new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), PICK_FOLDER);
            } catch (ActivityNotFoundException e) {
                nativeFolderPicked(null);
            }
        });
        return true;
    }

    /** Whether Syncative may read and write anywhere in shared storage, which syncing folders there needs. */
    public static boolean hasStorageAccess(Context context) {
        if (Build.VERSION.SDK_INT >= 30) {
            return Environment.isExternalStorageManager();
        }
        return context.checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED;
    }

    /** Asks for {@link #hasStorageAccess} from the window, or opens the setting in a task of its own while there is none. */
    public static void askForStorageAccessFrom(Context context) {
        Activity current = activity.get();
        if (current != null) {
            current.runOnUiThread(() -> askForStorageAccess(current));
            return;
        }
        if (Build.VERSION.SDK_INT >= 30) {
            try {
                context.startActivity(new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:" + context.getPackageName())).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            } catch (ActivityNotFoundException e) {
                Log.w(TAG, "no all files access settings", e);
            }
        }
    }

    private static void askForStorageAccess(Activity current) {
        if (Build.VERSION.SDK_INT < 30) {
            current.requestPermissions(new String[] { Manifest.permission.WRITE_EXTERNAL_STORAGE }, ASK_STORAGE);
            return;
        }
        try {
            current.startActivity(new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:" + current.getPackageName())));
        } catch (ActivityNotFoundException e) {
            current.startActivity(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
        }
    }

    /** The file path of a folder from the picker: "primary:Documents/Notes" is /storage/emulated/0/Documents/Notes, other volumes are under /storage/<id>. Null for folders of other providers (cloud apps, Downloads), which have no path. */
    static String treeToPath(Uri tree) {
        if (tree == null || !"com.android.externalstorage.documents".equals(tree.getAuthority())) {
            return null;
        }
        String id = DocumentsContract.getTreeDocumentId(tree);
        int colon = id.indexOf(':');
        if (colon < 0) {
            return null;
        }
        String volume = id.substring(0, colon);
        String relative = id.substring(colon + 1);
        String root = "primary".equals(volume) ? Environment.getExternalStorageDirectory().getPath() : "/storage/" + volume;
        return relative.isEmpty() ? root : root + "/" + relative;
    }

    // Keystore --------------------------------------------------------------

    /** AES-GCM with a key that never leaves the Android Keystore. Returns the IV followed by the ciphertext, null on failure. */
    public static synchronized byte[] encrypt(byte[] plain) {
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, key());
            byte[] iv = cipher.getIV();
            byte[] sealed = cipher.doFinal(plain);
            byte[] out = Arrays.copyOf(iv, iv.length + sealed.length);
            System.arraycopy(sealed, 0, out, iv.length, sealed.length);
            return out;
        } catch (Exception e) {
            Log.e(TAG, "encrypt failed", e);
            return null;
        }
    }

    /** Reverses {@link #encrypt}; null on failure (wrong key, tampered data). */
    public static synchronized byte[] decrypt(byte[] sealed) {
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, sealed, 0, IV_LENGTH));
            return cipher.doFinal(sealed, IV_LENGTH, sealed.length - IV_LENGTH);
        } catch (Exception e) {
            Log.e(TAG, "decrypt failed", e);
            return null;
        }
    }

    private static SecretKey key() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        if (store.containsAlias(KEY_ALIAS)) {
            return ((KeyStore.SecretKeyEntry) store.getEntry(KEY_ALIAS, null)).getSecretKey();
        }
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(KEY_ALIAS, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }
}
