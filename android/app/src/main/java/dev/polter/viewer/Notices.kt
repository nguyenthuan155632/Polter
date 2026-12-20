package dev.polter.viewer

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent

/** Notification channels and the finished-job alert. */
object Notices {
    const val SESSION_CHANNEL = "session"
    private const val JOBS_CHANNEL = "jobs"
    const val SESSION_ID = 1
    private const val JOB_ID = 2

    fun createChannels(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        val session = NotificationChannel(
            SESSION_CHANNEL, context.getString(R.string.channel_session), NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = context.getString(R.string.channel_session_about)
            setShowBadge(false)
        }
        val jobs = NotificationChannel(
            JOBS_CHANNEL, context.getString(R.string.channel_jobs), NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = context.getString(R.string.channel_jobs_about)
            enableVibration(true)
            vibrationPattern = longArrayOf(0, 90, 70, 90)
        }
        manager.createNotificationChannels(listOf(session, jobs))
    }

    /** Brings the viewer back to the front. */
    fun openViewer(context: Context): PendingIntent = PendingIntent.getActivity(
        context,
        0,
        Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /**
     * Whether a finished-job notification can show: notifications allowed for the app (the
     * Android 13 permission included) and its channel not turned off.
     */
    fun jobsAllowed(context: Context): Boolean {
        val manager = context.getSystemService(NotificationManager::class.java)
        if (!manager.areNotificationsEnabled()) return false
        val channel = manager.getNotificationChannel(JOBS_CHANNEL) ?: return true
        return channel.importance != NotificationManager.IMPORTANCE_NONE
    }

    /**
     * The page's own message (already in the viewer's language) as a heads-up notification,
     * replacing the previous one. Posted only while the viewer is out of sight ([JobAlerts]).
     */
    fun jobDone(context: Context, text: String) {
        val manager = context.getSystemService(NotificationManager::class.java)
        val notice = Notification.Builder(context, JOBS_CHANNEL)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.getString(R.string.job_done_title))
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setCategory(Notification.CATEGORY_STATUS)
            .setContentIntent(openViewer(context))
            .setAutoCancel(true)
            .setShowWhen(true)
            .build()
        manager.notify(JOB_ID, notice)
    }

    fun clearJobDone(context: Context) {
        context.getSystemService(NotificationManager::class.java).cancel(JOB_ID)
    }
}
