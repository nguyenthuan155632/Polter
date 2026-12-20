package dev.polter.viewer

import android.content.Context
import android.net.Uri
import androidx.core.content.edit

/** What the shell remembers: the host link (with its token, if any) and the keyboard mode. */
class Settings(context: Context) {
    private val prefs = context.applicationContext.getSharedPreferences("polter", Context.MODE_PRIVATE)

    /**
     * The link as it was given. The viewer drops `?token=` from the address bar after load and
     * the host keeps it in a session cookie, which a restart loses; loading this link again
     * hands the token over once more.
     */
    var hostUrl: String?
        get() = prefs.getString(KEY_HOST, null)
        set(value) = prefs.edit {
            putString(KEY_HOST, value)
            if (value != null) putString(KEY_HOSTS, SavedHosts.store(SavedHosts.opened(hosts, value)))
        }

    /** The computers opened before, latest first; the one in use is among them. */
    val hosts: List<SavedHost>
        get() {
            if (prefs.contains(KEY_HOSTS)) return SavedHosts.parse(prefs.getString(KEY_HOSTS, null))
            // From before the list was kept: the one link the app knew.
            return listOfNotNull(prefs.getString(KEY_HOST, null)?.let(::SavedHost))
        }

    fun renameHost(key: String, name: String?) = prefs.edit { putString(KEY_HOSTS, SavedHosts.store(SavedHosts.renamed(hosts, key, name))) }

    fun forgetHost(key: String) = prefs.edit { putString(KEY_HOSTS, SavedHosts.store(SavedHosts.without(hosts, key))) }

    var keyboardMode: KeyboardMode
        get() = KeyboardMode.from(prefs.getString(KEY_KEYBOARD, null))
        set(value) = prefs.edit { putString(KEY_KEYBOARD, value.wire) }

    /** Terminal mode asks for a password-style field, which also stops Samsung's auto spacing. */
    var strictTerminal: Boolean
        get() = prefs.getBoolean(KEY_STRICT, true)
        set(value) = prefs.edit { putBoolean(KEY_STRICT, value) }

    /** The picture decoded by the phone and drawn under the viewer (see NativeVideo). */
    var nativeVideo: Boolean
        get() = prefs.getBoolean(KEY_NATIVE_VIDEO, true)
        set(value) = prefs.edit { putBoolean(KEY_NATIVE_VIDEO, value) }

    var askedForNotifications: Boolean
        get() = prefs.getBoolean(KEY_ASKED, false)
        set(value) = prefs.edit { putBoolean(KEY_ASKED, value) }

    companion object {
        private const val KEY_HOST = "host"
        private const val KEY_HOSTS = "hosts"
        private const val KEY_KEYBOARD = "keyboard"
        private const val KEY_STRICT = "strictTerminal"
        private const val KEY_ASKED = "askedNotifications"
        private const val KEY_NATIVE_VIDEO = "nativeVideo"

        /** An http(s) link with a host, trimmed; a bare name gets https://. Null when it is not one. */
        fun cleanLink(text: String?): String? {
            val raw = text?.trim().orEmpty()
            if (raw.isEmpty() || raw.any { it.isWhitespace() }) return null
            val withScheme = if (raw.contains("://")) raw else "https://$raw"
            val uri = Uri.parse(withScheme)
            if (uri.scheme !in setOf("http", "https") || uri.host.isNullOrEmpty()) return null
            return withScheme
        }

        /** The first http(s) link inside shared text. */
        fun linkIn(text: String?): String? =
            text?.let { Regex("""https?://\S+""").find(it)?.value }?.let(::cleanLink)

    }
}

enum class KeyboardMode(val wire: String) {
    TERMINAL("terminal"),
    NORMAL("normal");

    companion object {
        fun from(wire: String?) = entries.firstOrNull { it.wire == wire } ?: TERMINAL
    }
}
