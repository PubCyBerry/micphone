package com.micphone.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

/**
 * Foreground microphone service holding a minimal PARTIAL_WAKE_LOCK only while streaming,
 * allowing the phone screen to stay completely OFF with lock-screen Mute & Stop controls.
 */
public final class MicService extends Service {
    public static final String ACTION_START = "com.micphone.app.START";
    public static final String ACTION_STOP = "com.micphone.app.STOP";
    public static final String ACTION_TOGGLE_MUTE = "com.micphone.app.TOGGLE_MUTE";

    public static final String EXTRA_IP = "ip";
    public static final String EXTRA_PORT = "port";
    public static final String EXTRA_PIN = "pin";
    public static final String EXTRA_POWER_MODE = "power_mode";
    public static final String EXTRA_VOICE_DSP = "voice_dsp";
    public static final String EXTRA_GAIN = "gain";
    public static final String EXTRA_GATE = "gate";

    private static final String CHANNEL_ID = "micphone_stream";
    private static final int NOTIF_ID = 48765;

    public static volatile boolean isStreaming = false;
    public static volatile boolean isMuted = false;
    public static volatile String activeTarget = "";
    public static volatile int lastErrorCode = 0;

    private PowerManager.WakeLock wakeLock;

    @Override
    public void onCreate() {
        super.onCreate();
        ensureChannel();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null) {
            stopSelf();
            return START_NOT_STICKY;
        }
        String action = intent.getAction();
        if (ACTION_STOP.equals(action)) {
            shutdownStream();
            stopSelf();
            return START_NOT_STICKY;
        }
        if (ACTION_TOGGLE_MUTE.equals(action)) {
            if (isStreaming) {
                isMuted = !isMuted;
                NativeEngine.nativeSetMuted(isMuted);
                updateNotification();
            }
            return START_NOT_STICKY;
        }

        if (ACTION_START.equals(action)) {
            String ip = intent.getStringExtra(EXTRA_IP);
            int port = intent.getIntExtra(EXTRA_PORT, 48765);
            int pin = intent.getIntExtra(EXTRA_PIN, 0);
            int powerMode = intent.getIntExtra(EXTRA_POWER_MODE, 1);
            boolean voiceDsp = intent.getBooleanExtra(EXTRA_VOICE_DSP, true);
            int gain = intent.getIntExtra(EXTRA_GAIN, 100);
            int gate = intent.getIntExtra(EXTRA_GATE, 180);

            int packedIp = NativeEngine.packIpv4(ip);
            if (packedIp == 0) {
                lastErrorCode = -1;
                stopSelf();
                return START_NOT_STICKY;
            }

            activeTarget = ip + ":" + port;
            isMuted = false;
            Notification notif = buildNotification();
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
            } else {
                startForeground(NOTIF_ID, notif);
            }

            acquireCpuWakeLock();
            NativeEngine.nativeSetGainAndGate(gain, gate);
            int rc = NativeEngine.nativeStart(packedIp, port, pin, powerMode, voiceDsp);
            if (rc != 0) {
                lastErrorCode = rc;
                shutdownStream();
                stopSelf();
                return START_NOT_STICKY;
            }
            lastErrorCode = 0;
            isStreaming = true;
            updateNotification();
        }
        return START_STICKY;
    }

    private void acquireCpuWakeLock() {
        if (wakeLock != null && wakeLock.isHeld()) return;
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        if (pm != null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "MicPhone::AudioStreamLock");
            wakeLock.setReferenceCounted(false);
            wakeLock.acquire();
        }
    }

    private void releaseCpuWakeLock() {
        if (wakeLock != null && wakeLock.isHeld()) {
            try {
                wakeLock.release();
            } catch (RuntimeException ignored) {}
        }
        wakeLock = null;
    }

    private void shutdownStream() {
        NativeEngine.nativeStop();
        isStreaming = false;
        isMuted = false;
        activeTarget = "";
        releaseCpuWakeLock();
        stopForeground(true);
    }

    @Override
    public void onDestroy() {
        shutdownStream();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void ensureChannel() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) return;
        NotificationChannel ch = new NotificationChannel(
                CHANNEL_ID,
                "MicPhone Wireless Stream",
                NotificationManager.IMPORTANCE_LOW
        );
        ch.setDescription("Keeps wireless microphone active while screen is off");
        ch.setShowBadge(false);
        nm.createNotificationChannel(ch);
    }

    private void updateNotification() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null && isStreaming) {
            nm.notify(NOTIF_ID, buildNotification());
        }
    }

    private Notification buildNotification() {
        Intent openIntent = new Intent(this, MainActivity.class);
        int piFlags = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE;
        PendingIntent contentPi = PendingIntent.getActivity(this, 0, openIntent, piFlags);

        Intent muteIntent = new Intent(this, MicService.class).setAction(ACTION_TOGGLE_MUTE);
        PendingIntent mutePi = PendingIntent.getService(this, 1, muteIntent, piFlags);

        Intent stopIntent = new Intent(this, MicService.class).setAction(ACTION_STOP);
        PendingIntent stopPi = PendingIntent.getService(this, 2, stopIntent, piFlags);

        String title = isMuted ? "MicPhone · Muted" : "MicPhone · Live";
        String body = "Streaming to " + activeTarget + " (Screen can be turned off)";

        return new Notification.Builder(this, CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_mic)
                .setContentTitle(title)
                .setContentText(body)
                .setContentIntent(contentPi)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .addAction(new Notification.Action.Builder(
                        null, isMuted ? "Unmute" : "Mute", mutePi).build())
                .addAction(new Notification.Action.Builder(
                        null, "Stop", stopPi).build())
                .build();
    }
}
