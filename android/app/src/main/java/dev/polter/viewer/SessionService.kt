package dev.polter.viewer

import android.app.Notification
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.ServiceCompat

/**
 * Keeps the process, the CPU and Wi-Fi awake while a session is connected, so that switching
 * to another app does not end the stream at once. Its notification has a Disconnect button.
 */
class SessionService : Service() {
    private var cpu: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_DISCONNECT) {
            onDisconnect?.invoke()
            stopSelf()
            return START_NOT_STICKY
        }
        try {
            ServiceCompat.startForeground(
                this, Notices.SESSION_ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK,
            )
        } catch (e: IllegalStateException) {
            // Android 12+ refuses a start from the background; the session simply goes unguarded.
            Log.w(TAG, "foreground start refused", e)
            stopSelf()
            return START_NOT_STICKY
        }
        holdLocks()
        running = true
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        running = false
        cpu?.takeIf { it.isHeld }?.release()
        wifi?.takeIf { it.isHeld }?.release()
        super.onDestroy()
    }

    private fun holdLocks() {
        if (cpu == null) {
            cpu = getSystemService(PowerManager::class.java)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "polter:session")
                .apply { setReferenceCounted(false); acquire(CPU_LIMIT_MS) }
        }
        if (wifi == null) {
            @Suppress("DEPRECATION")
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifi = applicationContext.getSystemService(WifiManager::class.java)
                ?.createWifiLock(mode, "polter:session")
                ?.apply { setReferenceCounted(false); acquire() }
        }
    }

    private fun notification(): Notification {
        val disconnect = PendingIntent.getService(
            this,
            1,
            Intent(this, SessionService::class.java).setAction(ACTION_DISCONNECT),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val action = Notification.Action.Builder(null, getString(R.string.disconnect), disconnect).build()
        val builder = Notification.Builder(this, Notices.SESSION_CHANNEL)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.session_running))
            .setContentText(getString(R.string.session_running_text))
            .setContentIntent(Notices.openViewer(this))
            .setOngoing(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .addAction(action)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
        }
        return builder.build()
    }

    companion object {
        private const val TAG = "PolterSession"
        /** A forgotten session does not hold the CPU awake for ever. */
        private const val CPU_LIMIT_MS = 12 * 60 * 60 * 1000L
        private const val ACTION_DISCONNECT = "dev.polter.viewer.DISCONNECT"

        /** Whether the session is being kept alive; the page samples while hidden only then. */
        @Volatile
        var running = false
            private set

        /** Set by the viewer screen: ends the session when Disconnect is tapped. */
        var onDisconnect: (() -> Unit)? = null

        fun start(context: Context) {
            try {
                context.startForegroundService(Intent(context, SessionService::class.java))
            } catch (e: IllegalStateException) {
                Log.w(TAG, "session service not started", e)
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, SessionService::class.java))
        }
    }
}
