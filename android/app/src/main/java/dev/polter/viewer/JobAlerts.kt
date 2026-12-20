package dev.polter.viewer

/**
 * When a finished job may become a notification, and the bookkeeping of the background ticks.
 *
 * The viewer decides that a job finished (web/src/ui/quiet-watch.js); the app only posts its
 * notification while it is out of sight, and not in the first moments after it went out of
 * sight: the viewer's own rule cannot end a job that soon, so a jobDone then comes from an older
 * viewer reading the change of visibility itself. `adb logcat -s PolterJobs` shows each step.
 */
object JobAlerts {
    const val TAG = "PolterJobs"

    /** A job cannot be found finished sooner than this after the app went out of sight. */
    const val SETTLE_AFTER_HIDDEN_MS = 12_000L

    enum class Decision(val reason: String) {
        POST("posted"),
        EMPTY("no text"),
        NO_SESSION("no live session"),
        VISIBLE("the app is on screen"),
        JUST_HIDDEN("the app went out of sight only just now"),
        NOTIFICATIONS_OFF("notifications are off for Polter"),
    }

    /**
     * What to do with the viewer's jobDone. `hiddenForMs` is how long the app has been out of
     * sight (ignored while `visible`).
     */
    fun decide(
        text: String,
        visible: Boolean,
        hiddenForMs: Long,
        sessionLive: Boolean,
        notificationsAllowed: Boolean,
    ): Decision = when {
        text.isBlank() -> Decision.EMPTY
        visible -> Decision.VISIBLE
        !sessionLive -> Decision.NO_SESSION
        hiddenForMs < SETTLE_AFTER_HIDDEN_MS -> Decision.JUST_HIDDEN
        !notificationsAllowed -> Decision.NOTIFICATIONS_OFF
        else -> Decision.POST
    }

    /** The viewer's figures about the job, for the log: "busy 41 s over 63 s, quiet 10 s". */
    fun describe(busySeconds: Int?, ranSeconds: Int?, quietSeconds: Int?): String {
        if (busySeconds == null && ranSeconds == null) return "no figures (an older viewer)"
        val parts = mutableListOf<String>()
        busySeconds?.let { parts += "busy $it s" }
        ranSeconds?.let { parts += "over $it s" }
        quietSeconds?.let { parts += "then quiet $it s" }
        return parts.joinToString(" ")
    }
}

/**
 * Counts the ticks sent to a hidden viewer and its answers. A hidden page's timers stop after
 * about a minute, so the app paces its once-a-second sampling; a viewer that does not answer is
 * an older one (it cannot watch for finished jobs past that minute) or a page that is frozen.
 */
class BackgroundTicks(private val reportEvery: Int = 30, private val silentAfterMs: Long = 5_000L) {
    var sent = 0
        private set
    var answered = 0
        private set
    private var startedAt = 0L
    private var lastAnswerAt = -1L
    private var warnedSilent = false

    fun start(now: Long) {
        sent = 0
        answered = 0
        startedAt = now
        lastAnswerAt = -1L
        warnedSilent = false
    }

    fun answer(now: Long) {
        answered += 1
        lastAnswerAt = now
        warnedSilent = false
    }

    /**
     * Notes one tick sent at `now`. Answers a line to log, or null: a summary every
     * `reportEvery` ticks, and a warning once when the viewer stops answering.
     */
    fun sentOne(now: Long): String? {
        sent += 1
        val since = if (lastAnswerAt < 0) now - startedAt else now - lastAnswerAt
        if (!warnedSilent && since >= silentAfterMs && sent * 1000L >= silentAfterMs) {
            warnedSilent = true
            return if (lastAnswerAt < 0) {
                "the viewer does not answer the background ticks: it cannot watch for finished jobs (an older host's viewer?)"
            } else {
                "the viewer stopped answering ${since / 1000} s ago: the page may be frozen"
            }
        }
        if (sent % reportEvery == 0) return "in the background ${(now - startedAt) / 1000} s: $sent ticks, $answered answered"
        return null
    }
}
