package dev.polter.viewer

import android.net.Uri
import android.webkit.WebView
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONObject

/**
 * `window.PolterShell` in the viewer: JSON messages both ways, offered only to pages from the
 * configured host's origin (the WebView itself enforces the allow-list).
 *
 * From the page: hello, session {live}, working {on}, jobDone {text, busySeconds?, ranSeconds?,
 * quietSeconds?}, jobWatch {event, ...} (logged), tock, keyboard {mode}, clipboard {id}, computers.
 * To the page: state {keyboard, watched, nativeVideo, arrayBuffers, computers, inSight}, clipboard {id, text},
 * keyboardCover {px}, tick (once a second while the app is out of sight; answered with tock).
 *
 * Native video ([NativeVideo]) adds: from the page video, videoPlace, videoFrame (base64),
 * clockSync and the frames themselves as ArrayBuffers; clock {id, sent} pings are answered
 * here at once with this app's clock. To the page: video, videoStats.
 */
class Bridge(private val handler: Handler) {
    interface Handler {
        /** A page said hello; `coversKeyboard` when it lays itself out around a keyboard drawn over it. */
        fun onHello(coversKeyboard: Boolean)
        fun onSession(live: Boolean)
        /** The viewer found a long job finished; `details` is its whole message. */
        fun onJobDone(text: String, details: JSONObject)
        /** A change of the viewer's finished-job watch, for the log. */
        fun onJobWatch(details: JSONObject)
        /** The viewer answered a background tick. */
        fun onTock()
        /** Something is running on the remote screen, or it has gone quiet. */
        fun onWorking(on: Boolean)
        fun onKeyboardMode(mode: KeyboardMode)
        /** The page's button back to the list of computers. */
        fun onShowComputers()
        fun readClipboard(): String?
        fun state(): JSONObject
        fun onVideoMessage(type: String, body: JSONObject)
        fun onVideoFrame(bytes: ByteArray)
    }

    /** The main frame's channel back, from its latest message. */
    private var page: JavaScriptReplyProxy? = null

    /** Installs the object; false when this WebView is too old to offer it. */
    fun install(webView: WebView, origin: String): Boolean {
        if (!WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) return false
        WebViewCompat.addWebMessageListener(webView, NAME, setOf(origin)) { _, message, _, isMainFrame, reply ->
            if (isMainFrame) receive(message, reply)
        }
        return true
    }

    /** Tells the page the shell's state again (keyboard mode, background watch). */
    fun pushState() {
        send(handler.state().put("type", "state"))
    }

    /** Forgets the page; a new one says hello first. */
    fun detach() {
        page = null
    }

    private fun receive(message: WebMessageCompat, reply: JavaScriptReplyProxy) {
        if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER) &&
            message.type == WebMessageCompat.TYPE_ARRAY_BUFFER
        ) {
            page = reply
            handler.onVideoFrame(message.arrayBuffer)
            return
        }
        val body = runCatching { JSONObject(message.data ?: return) }.getOrNull() ?: return
        page = reply
        when (val type = body.optString("type")) {
            "hello" -> {
                handler.onHello(body.optBoolean("keyboardCover"))
                pushState()
            }
            "session" -> handler.onSession(body.optBoolean("live"))
            "jobDone" -> handler.onJobDone(body.optString("text"), body)
            "jobWatch" -> handler.onJobWatch(body)
            "tock" -> handler.onTock()
            "working" -> handler.onWorking(body.optBoolean("on"))
            "keyboard" -> handler.onKeyboardMode(KeyboardMode.from(body.optString("mode")))
            "computers" -> handler.onShowComputers()
            "clipboard" -> send(
                JSONObject()
                    .put("type", "clipboard")
                    .put("id", body.opt("id"))
                    .put("text", handler.readClipboard() ?: JSONObject.NULL),
            )
            "clock" -> send(
                JSONObject()
                    .put("type", "clock")
                    .put("id", body.opt("id"))
                    .put("sent", body.opt("sent"))
                    .put("at", VideoClock.nowMs()),
            )
            "video", "videoPlace", "videoFrame", "clockSync" -> handler.onVideoMessage(type, body)
        }
    }

    /** Sends one message to the page, if one is listening. UI thread only. */
    fun send(body: JSONObject) {
        page?.postMessage(body.toString())
    }

    companion object {
        const val NAME = "PolterShell"

        /** Whether the page can post ArrayBuffers (native video frames go as base64 otherwise). */
        fun arrayBuffersSupported(): Boolean = WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER)

        /** Allow-list rule for a link: scheme, host and a port only when it is not the default. */
        fun originRule(link: String): String {
            val uri = Uri.parse(link)
            val scheme = uri.scheme ?: "https"
            val default = if (scheme == "http") 80 else 443
            val port = uri.port.takeIf { it != -1 && it != default }?.let { ":$it" } ?: ""
            return "$scheme://${uri.host}$port"
        }
    }
}
