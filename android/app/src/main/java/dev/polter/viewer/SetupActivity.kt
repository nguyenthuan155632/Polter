package dev.polter.viewer

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ShortcutInfo
import android.content.pm.ShortcutManager
import android.graphics.drawable.Icon
import android.os.Build
import android.os.Bundle
import android.provider.Settings as SystemSettings
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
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
        // A computer picked from the app icon's menu: opened at once, if it is still known.
        if (intent.action == ACTION_SWITCH) {
            val known = settings.hosts.firstOrNull { it.key == intent.getStringExtra(EXTRA_HOST) }
            if (known != null) {
                openHost(known.url)
                return
            }
        }
        setContentView(R.layout.setup)
        link = findViewById(R.id.host_url)
        error = findViewById(R.id.host_error)

        val offered = intent.getStringExtra(EXTRA_LINK)
            ?: Settings.linkIn(intent.takeIf { it.action == Intent.ACTION_SEND }?.getStringExtra(Intent.EXTRA_TEXT))
        if (savedInstanceState == null) link.setText(offered ?: settings.hostUrl.orEmpty())

        showHosts()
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
        findViewById<Button>(R.id.jobs_allow).setOnClickListener { allowNotifications() }
    }

    override fun onResume() {
        super.onResume()
        if (::link.isInitialized) showJobsState()
    }

    // Whether finished jobs can be told; a refusal is said here rather than failing unseen.
    private fun showJobsState() {
        Notices.createChannels(this)
        val allowed = Notices.jobsAllowed(this)
        findViewById<TextView>(R.id.jobs_state).setText(if (allowed) R.string.setup_jobs_on else R.string.setup_jobs_off)
        findViewById<View>(R.id.jobs_allow).visibility = if (allowed) View.GONE else View.VISIBLE
    }

    // Asks once more where Android still lets the app ask; otherwise opens the app's
    // notification settings.
    private fun allowNotifications() {
        val permission = Manifest.permission.POST_NOTIFICATIONS
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED &&
            (!settings.askedForNotifications || shouldShowRequestPermissionRationale(permission))
        ) {
            settings.askedForNotifications = true
            requestPermissions(arrayOf(permission), ASK_NOTIFICATIONS)
            return
        }
        val intent = Intent(SystemSettings.ACTION_APP_NOTIFICATION_SETTINGS)
            .putExtra(SystemSettings.EXTRA_APP_PACKAGE, packageName)
        runCatching { startActivity(intent) }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == ASK_NOTIFICATIONS) showJobsState()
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
        openHost(clean)
    }

    /** The computers opened before: tap to open, touch and hold to forget. */
    private fun showHosts() {
        val hosts = settings.hosts
        val list = findViewById<LinearLayout>(R.id.hosts)
        val shown = if (hosts.isEmpty()) View.GONE else View.VISIBLE
        list.visibility = shown
        findViewById<View>(R.id.hosts_title).visibility = shown
        findViewById<View>(R.id.hosts_note).visibility = shown
        list.removeAllViews()
        val current = settings.hostUrl?.let(SavedHost::keyOf)
        val density = resources.displayMetrics.density
        for (host in hosts) {
            val row = TextView(this)
            row.text = if (host.key == current) getString(R.string.setup_host_current, host.label) else host.label
            row.setTextColor(getColor(if (host.key == current) R.color.ghost else R.color.text))
            row.textSize = 16f
            row.minHeight = (52 * density).toInt()
            row.gravity = android.view.Gravity.CENTER_VERTICAL
            row.setPadding((16 * density).toInt(), 0, (16 * density).toInt(), 0)
            row.isClickable = true
            row.isFocusable = true
            row.setOnClickListener { openHost(host.url) }
            row.setOnLongClickListener {
                AlertDialog.Builder(this)
                    .setTitle(host.label)
                    .setItems(arrayOf(getString(R.string.rename), getString(R.string.forget))) { _, which ->
                        if (which == 0) renameHost(host) else forgetHost(host)
                    }
                    .show()
                true
            }
            list.addView(row, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        }
    }

    private fun renameHost(host: SavedHost) {
        val density = resources.displayMetrics.density
        val field = EditText(this)
        field.setText(host.name.orEmpty())
        field.hint = getString(R.string.rename_host_hint)
        field.setSingleLine()
        field.filters = arrayOf(android.text.InputFilter.LengthFilter(SavedHosts.NAME_LIMIT))
        field.setSelection(field.text.length)
        val box = android.widget.FrameLayout(this)
        box.setPadding((20 * density).toInt(), (8 * density).toInt(), (20 * density).toInt(), 0)
        box.addView(field)
        AlertDialog.Builder(this)
            .setTitle(host.address)
            .setView(box)
            .setPositiveButton(R.string.save) { _, _ ->
                settings.renameHost(host.key, field.text.toString())
                publishShortcuts()
                showHosts()
            }
            .setNegativeButton(R.string.cancel, null)
            .show()
    }

    private fun forgetHost(host: SavedHost) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.forget_host_title, host.label))
            .setMessage(R.string.forget_host_message)
            .setPositiveButton(R.string.forget) { _, _ ->
                settings.forgetHost(host.key)
                publishShortcuts()
                showHosts()
            }
            .setNegativeButton(R.string.cancel, null)
            .show()
    }

    private fun openHost(url: String) {
        settings.hostUrl = url
        publishShortcuts()
        startActivity(
            Intent(this, MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_RELOAD, true)
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP),
        )
        finish()
    }

    /** The other computers in the menu of the app icon (touch and hold it), for a quick switch. */
    private fun publishShortcuts() {
        val manager = getSystemService(ShortcutManager::class.java) ?: return
        val current = settings.hostUrl?.let(SavedHost::keyOf)
        val room = (manager.maxShortcutCountPerActivity - 1).coerceIn(0, 3)
        val others = settings.hosts.filter { it.key != current }.take(room).map { host ->
            ShortcutInfo.Builder(this, "host:" + host.key)
                .setShortLabel(host.label)
                .setIcon(Icon.createWithResource(this, R.mipmap.ic_launcher))
                .setIntent(Intent(this, SetupActivity::class.java).setAction(ACTION_SWITCH).putExtra(EXTRA_HOST, host.key))
                .build()
        }
        runCatching { manager.dynamicShortcuts = others }
    }

    companion object {
        const val ACTION_SWITCH = "dev.polter.viewer.SWITCH"
        const val EXTRA_HOST = "dev.polter.viewer.HOST"
        const val EXTRA_LINK = "dev.polter.viewer.LINK"
        private const val ASK_NOTIFICATIONS = 7
    }
}
