package dev.polter.viewer

import android.app.Activity
import android.content.ClipboardManager
import android.content.Intent
import android.os.Bundle
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.RadioGroup
import android.widget.TextView

/** Where the host is, and how the keyboard behaves. Shown on first run and from Back → Settings. */
class SetupActivity : Activity() {
    private lateinit var settings: Settings
    private lateinit var link: EditText
    private lateinit var error: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        settings = Settings(this)
        setContentView(R.layout.setup)
        link = findViewById(R.id.host_url)
        error = findViewById(R.id.host_error)

        val offered = intent.getStringExtra(EXTRA_LINK)
            ?: Settings.linkIn(intent.takeIf { it.action == Intent.ACTION_SEND }?.getStringExtra(Intent.EXTRA_TEXT))
        if (savedInstanceState == null) link.setText(offered ?: settings.hostUrl.orEmpty())

        findViewById<Button>(R.id.paste).setOnClickListener { paste() }
        findViewById<Button>(R.id.open).setOnClickListener { open() }
        link.setOnEditorActionListener { _, action, _ ->
            (action == EditorInfo.IME_ACTION_GO).also { if (it) open() }
        }

        val modes = findViewById<RadioGroup>(R.id.keyboard_mode)
        modes.check(if (settings.keyboardMode == KeyboardMode.TERMINAL) R.id.keyboard_terminal else R.id.keyboard_normal)
        modes.setOnCheckedChangeListener { _, id ->
            settings.keyboardMode = if (id == R.id.keyboard_normal) KeyboardMode.NORMAL else KeyboardMode.TERMINAL
        }
        findViewById<CheckBox>(R.id.keyboard_strict).apply {
            isChecked = settings.strictTerminal
            setOnCheckedChangeListener { _, checked -> settings.strictTerminal = checked }
        }
        findViewById<CheckBox>(R.id.native_video).apply {
            isChecked = settings.nativeVideo
            setOnCheckedChangeListener { _, checked -> settings.nativeVideo = checked }
        }
    }

    private fun paste() {
        val clip = getSystemService(ClipboardManager::class.java).primaryClip ?: return
        if (clip.itemCount == 0) return
        val text = clip.getItemAt(0).coerceToText(this)?.toString()
        link.setText(Settings.linkIn(text) ?: text?.trim().orEmpty())
        link.setSelection(link.text.length)
    }

    private fun open() {
        val clean = Settings.cleanLink(link.text.toString())
        if (clean == null) {
            error.visibility = View.VISIBLE
            return
        }
        error.visibility = View.GONE
        settings.hostUrl = clean
        startActivity(
            Intent(this, MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_RELOAD, true)
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP),
        )
        finish()
    }

    companion object {
        const val EXTRA_LINK = "dev.polter.viewer.LINK"
    }
}
