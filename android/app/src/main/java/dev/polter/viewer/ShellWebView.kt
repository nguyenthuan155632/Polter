package dev.polter.viewer

import android.content.Context
import android.text.InputType
import android.view.View
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.webkit.WebView

/**
 * The viewer's WebView. In terminal mode it changes only what the keyboard is told about the
 * focused field: the connection itself stays the WebView's own, so text, composition and
 * deletes reach the page as the same DOM events a browser fires, and the viewer's text sink
 * handles them as it does in a browser.
 */
class ShellWebView(context: Context) : WebView(context) {
    var keyboardMode = KeyboardMode.TERMINAL
        set(value) {
            if (field == value) return
            field = value
            refreshKeyboard()
        }

    var strictTerminal = true
        set(value) {
            if (field == value) return
            field = value
            refreshKeyboard()
        }

    /**
     * Keeps the page running while the window is out of sight. A page that is told it is hidden
     * has its timers stopped after about a minute and is then frozen altogether, so a watched
     * session's page is told it is still shown; the app says separately that it is out of sight.
     */
    var awakeOutOfSight = false
        set(value) {
            if (field == value) return
            field = value
            super.onWindowVisibilityChanged(if (value) View.VISIBLE else windowShown)
        }

    private var windowShown = View.GONE

    override fun onWindowVisibilityChanged(visibility: Int) {
        windowShown = visibility
        super.onWindowVisibilityChanged(if (awakeOutOfSight) View.VISIBLE else visibility)
    }

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        val connection = super.onCreateInputConnection(outAttrs) ?: return null
        if (keyboardMode == KeyboardMode.TERMINAL) toTerminal(outAttrs)
        return connection
    }

    // No suggestions, autocorrect, auto capitals or auto spacing. Composition stays on (this is
    // not TYPE_NULL), so Telex and other composing keyboards keep working.
    private fun toTerminal(attrs: EditorInfo) {
        val type = attrs.inputType
        if (type and InputType.TYPE_MASK_CLASS != InputType.TYPE_CLASS_TEXT) return
        val kept = type and InputType.TYPE_TEXT_FLAG_MULTI_LINE
        val variation =
            if (strictTerminal) InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD else InputType.TYPE_TEXT_VARIATION_NORMAL
        attrs.inputType = InputType.TYPE_CLASS_TEXT or variation or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or kept
        attrs.imeOptions = attrs.imeOptions or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
    }

    // The keyboard reads the field's settings only when it connects, so it is reconnected.
    private fun refreshKeyboard() {
        val keyboard = context.getSystemService(InputMethodManager::class.java) ?: return
        if (keyboard.isActive(this)) keyboard.restartInput(this)
    }
}
