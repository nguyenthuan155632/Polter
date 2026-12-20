package dev.polter.viewer

import android.Manifest
import android.annotation.SuppressLint
import android.app.AlertDialog
import android.app.DownloadManager
import android.content.ActivityNotFoundException
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.webkit.CookieManager
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.URLUtil
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import org.json.JSONObject

/** The viewer, served by the host, full screen in a WebView. */
class MainActivity : ComponentActivity(), Bridge.Handler {
    private lateinit var settings: Settings
    private lateinit var webView: ShellWebView
    private lateinit var nativeVideo: NativeVideo
    private val bridge = Bridge(this)
    private var hostUrl = ""
    private var sessionLive = false
    private lateinit var halo: CameraHalo
    /** Pixels of the window the keyboard covers, and whether the page handles that itself. */
    private var keyboardCover = 0
    private var pageCoversKeyboard = false
    private var visible = false
    /** When the viewer last went out of sight (elapsed realtime). */
    private var hiddenAt = 0L
    private val main = Handler(Looper.getMainLooper())
    private val ticks = BackgroundTicks()
    private var ticking = false
    /** Disconnect left a blank page; the host is loaded again when the viewer is shown. */
    private var reloadOnShow = false
    private var pendingFiles: ValueCallback<Array<Uri>>? = null
    /** Set by loadHost(): Back must not lead to the page shown before it. */
    private var freshStart = false

    private val pickFiles = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        val data = result.data
        val clip = data?.clipData
        val picked = if (clip != null && clip.itemCount > 0) {
            Array(clip.itemCount) { clip.getItemAt(it).uri }
        } else {
            WebChromeClient.FileChooserParams.parseResult(result.resultCode, data)
        }
        pendingFiles?.onReceiveValue(picked)
        pendingFiles = null
    }

    private val askNotifications = registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        settings = Settings(this)
        Notices.createChannels(this)
        val saved = settings.hostUrl
        if (saved == null) {
            val offered = intent?.data?.takeIf { it.scheme == "polter" }?.getQueryParameter("url")
            startActivity(Intent(this, SetupActivity::class.java).putExtra(SetupActivity.EXTRA_LINK, Settings.cleanLink(offered)))
            finish()
            return
        }
        hostUrl = saved
        if ((applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0) WebView.setWebContentsDebuggingEnabled(true)

        webView = ShellWebView(this)
        val root = FrameLayout(this)
        root.setBackgroundColor(getColor(R.color.night))
        // Native video is drawn on this surface, under the WebView; the page is see-through
        // over the picture while it shows.
        val videoSurface = SurfaceView(this)
        root.addView(videoSurface, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT))
        root.addView(webView, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT))
        halo = CameraHalo(this)
        root.addView(halo, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT))
        nativeVideo = NativeVideo(videoSurface, bridge::send) {
            Toast.makeText(this, R.string.native_video_failed, Toast.LENGTH_SHORT).show()
        }
        setContentView(root)
        fitAboveKeyboard(root)
        goImmersive()
        setUpWebView()
        bridge.install(webView, Bridge.originRule(hostUrl))
        SessionService.onDisconnect = ::disconnect
        onBackPressedDispatcher.addCallback(this, backHandler)

        loadHost()
        handleLink(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (intent.getBooleanExtra(EXTRA_RELOAD, false)) {
            val saved = settings.hostUrl ?: return
            // A new origin needs a new bridge allow-list, which only a fresh WebView takes.
            if (Bridge.originRule(saved) != Bridge.originRule(hostUrl)) {
                hostUrl = saved
                recreate()
                return
            }
            hostUrl = saved
            loadHost()
        }
        handleLink(intent)
    }

    private fun loadHost() {
        freshStart = true
        webView.loadUrl(hostUrl)
    }

    // polter://open?url=<link>: confirmed on the host screen before anything loads.
    private fun handleLink(intent: Intent?) {
        val data = intent?.data ?: return
        if (data.scheme != "polter") return
        intent.data = null
        val link = Settings.cleanLink(data.getQueryParameter("url")) ?: return
        startActivity(Intent(this, SetupActivity::class.java).putExtra(SetupActivity.EXTRA_LINK, link))
    }

    override fun onStart() {
        super.onStart()
        visible = true
        stopTicking()
        Notices.clearJobDone(this)
        webView.keyboardMode = settings.keyboardMode
        webView.strictTerminal = settings.strictTerminal
        applyNativeVideo()
        if (reloadOnShow) {
            reloadOnShow = false
            loadHost()
        }
        bridge.pushState()
    }

    override fun onStop() {
        visible = false
        hiddenAt = SystemClock.elapsedRealtime()
        CookieManager.getInstance().flush()
        if (sessionLive) {
            Log.i(JobAlerts.TAG, "out of sight with a live session: watching for finished jobs")
            startTicking()
        }
        bridge.pushState()
        super.onStop()
    }

    // A hidden page's timers stop after about a minute; the viewer samples the stream on these
    // ticks instead, so a job that finishes later is still noticed.
    private val tick = object : Runnable {
        override fun run() {
            if (!ticking) return
            if (visible || !sessionLive) {
                stopTicking()
                return
            }
            bridge.send(JSONObject().put("type", "tick"))
            ticks.sentOne(SystemClock.elapsedRealtime())?.let { Log.i(JobAlerts.TAG, it) }
            main.postDelayed(this, TICK_MS)
        }
    }

    private fun startTicking() {
        if (ticking) return
        ticking = true
        ticks.start(SystemClock.elapsedRealtime())
        main.postDelayed(tick, TICK_MS)
    }

    private fun stopTicking() {
        if (!ticking) return
        ticking = false
        main.removeCallbacks(tick)
        Log.i(JobAlerts.TAG, "background watch over: ${ticks.sent} ticks, ${ticks.answered} answered")
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) goImmersive()
    }

    override fun onDestroy() {
        stopTicking()
        if (::webView.isInitialized) {
            if (SessionService.onDisconnect == ::disconnect) SessionService.onDisconnect = null
            SessionService.stop(this)
            bridge.detach()
            nativeVideo.release()
            webView.destroy()
        }
        super.onDestroy()
    }

    // The WebView is see-through only with native video on: the page then decides where.
    private fun applyNativeVideo() {
        val on = settings.nativeVideo
        nativeVideo.enabled = on
        webView.setBackgroundColor(if (on) Color.TRANSPARENT else getColor(R.color.night))
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun setUpWebView() {
        webView.overScrollMode = View.OVER_SCROLL_NEVER
        webView.setBackgroundColor(getColor(R.color.night))
        with(webView.settings) {
            javaScriptEnabled = true
            domStorageEnabled = true
            mediaPlaybackRequiresUserGesture = false
            setSupportZoom(false)
            builtInZoomControls = false
            displayZoomControls = false
            allowFileAccess = false
            allowContentAccess = false
            setSupportMultipleWindows(false)
        }
        CookieManager.getInstance().setAcceptCookie(true)
        webView.webViewClient = ShellClient()
        webView.webChromeClient = ShellChrome()
        webView.setDownloadListener { url, userAgent, disposition, mimeType, _ ->
            download(url, userAgent, disposition, mimeType)
        }
    }

    private inner class ShellClient : WebViewClient() {
        // Pages of the host stay here; any other link opens in its own app.
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            val url = request.url.toString()
            if (Bridge.originRule(url) == Bridge.originRule(hostUrl)) return false
            try {
                startActivity(Intent(Intent.ACTION_VIEW, request.url))
            } catch (_: ActivityNotFoundException) {
                Toast.makeText(this@MainActivity, R.string.no_app_for_link, Toast.LENGTH_SHORT).show()
            }
            return true
        }

        override fun onPageStarted(view: WebView, url: String?, favicon: android.graphics.Bitmap?) {
            bridge.detach()
            pageCoversKeyboard = false
            nativeVideo.stop()
            onSession(false)
        }

        override fun onPageFinished(view: WebView, url: String?) {
            if (!freshStart || url == "about:blank") return
            freshStart = false
            view.clearHistory()
        }

        // The page's renderer died (memory pressure while in the background): start over.
        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            recreate()
            return true
        }
    }

    private inner class ShellChrome : WebChromeClient() {
        // Without this the WebView paints its grey play picture until the first frame arrives.
        override fun getDefaultVideoPoster(): android.graphics.Bitmap =
            android.graphics.Bitmap.createBitmap(1, 1, android.graphics.Bitmap.Config.ARGB_8888)

        override fun onShowFileChooser(
            view: WebView,
            callback: ValueCallback<Array<Uri>>,
            params: FileChooserParams,
        ): Boolean {
            pendingFiles?.onReceiveValue(null)
            pendingFiles = callback
            val chooser = params.createIntent()
            if (params.mode == FileChooserParams.MODE_OPEN_MULTIPLE) chooser.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
            return try {
                pickFiles.launch(chooser)
                true
            } catch (_: ActivityNotFoundException) {
                pendingFiles = null
                false
            }
        }

        // The viewer only receives media; it never needs the camera or microphone.
        override fun onPermissionRequest(request: PermissionRequest) {
            request.deny()
        }
    }

    private fun download(url: String, userAgent: String?, disposition: String?, mimeType: String?) {
        if (!URLUtil.isNetworkUrl(url)) return
        val name = URLUtil.guessFileName(url, disposition, mimeType)
        val request = DownloadManager.Request(Uri.parse(url))
            .setTitle(name)
            .setMimeType(mimeType)
            .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
            .setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, name)
        userAgent?.let { request.addRequestHeader("User-Agent", it) }
        // LAN / VPN mode admits requests by the cookie the link's token set.
        CookieManager.getInstance().getCookie(url)?.let { request.addRequestHeader("Cookie", it) }
        getSystemService(DownloadManager::class.java).enqueue(request)
        Toast.makeText(this, getString(R.string.download_started, name), Toast.LENGTH_SHORT).show()
    }

    // Back goes to the page first (it keeps its own history), then asks before leaving.
    private val backHandler = object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
            if (webView.canGoBack()) {
                webView.goBack()
                return
            }
            AlertDialog.Builder(this@MainActivity)
                .setTitle(R.string.leave_title)
                .setMessage(R.string.leave_message)
                .setPositiveButton(R.string.leave) { _, _ -> finish() }
                .setNegativeButton(R.string.stay, null)
                .setNeutralButton(R.string.settings) { _, _ ->
                    startActivity(Intent(this@MainActivity, SetupActivity::class.java))
                }
                .show()
        }
    }

    // Edge to edge, bars hidden until a swipe from the edge brings them back for a moment.
    private fun goImmersive() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        WindowCompat.setDecorFitsSystemWindows(window, false)
        WindowInsetsControllerCompat(window, window.decorView).apply {
            hide(WindowInsetsCompat.Type.systemBars())
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }
    }

    // Edge to edge the window no longer shrinks for the keyboard. A page that says it can is
    // told how much of it the keyboard covers and slides its picture itself: resizing the
    // WebView instead lays the whole page out again, which shows as a stutter. Any other page
    // gets a shorter WebView, as it would a shorter viewport in a browser.
    private fun fitAboveKeyboard(root: View) {
        ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
            keyboardCover = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
            view.setPadding(0, 0, 0, if (pageCoversKeyboard) 0 else keyboardCover)
            tellKeyboardCover()
            // The camera's cut-out, when it sits in the top edge: the halo is drawn round it.
            halo.setHole(cameraHole(insets))
            insets
        }
    }

    // The camera's own outline where the system gives it, which is tighter than the cut-out's
    // box (that one reaches up to the screen's edge).
    private fun cameraHole(insets: WindowInsetsCompat): android.graphics.Rect? {
        val cutout = insets.displayCutout ?: return null
        val box = cutout.boundingRects.firstOrNull { it.top <= 0 && !it.isEmpty } ?: return null
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val outline = android.graphics.RectF()
            @Suppress("DEPRECATION")
            cutout.cutoutPath?.computeBounds(outline, true)
            if (!outline.isEmpty && outline.width() <= box.width() * 1.5f) {
                return android.graphics.Rect().also { outline.roundOut(it) }
            }
        }
        return box
    }

    private fun tellKeyboardCover() {
        if (!pageCoversKeyboard) return
        val density = resources.displayMetrics.density
        bridge.send(JSONObject().put("type", "keyboardCover").put("px", keyboardCover / density))
    }

    override fun onHello(coversKeyboard: Boolean) {
        pageCoversKeyboard = coversKeyboard
        (webView.parent as? View)?.let { ViewCompat.requestApplyInsets(it) }
        tellKeyboardCover()
    }

    // Unloading the page ends the session; the viewer connects again when it is next shown.
    private fun disconnect() {
        runOnUiThread {
            onSession(false)
            webView.loadUrl("about:blank")
            reloadOnShow = true
            if (visible) moveTaskToBack(true)
        }
    }

    override fun onSession(live: Boolean) {
        if (live == sessionLive) return
        sessionLive = live
        webView.awakeOutOfSight = live
        if (live) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            holdFastestRefresh(true)
            askForNotificationsOnce()
            SessionService.start(this)
            if (!Notices.jobsAllowed(this)) Log.w(JobAlerts.TAG, "notifications are off: finished jobs cannot be told")
            if (!visible) startTicking()
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            holdFastestRefresh(false)
            halo.setWorking(false)
            SessionService.stop(this)
            stopTicking()
        }
        bridge.pushState()
    }

    /**
     * Keeps the screen at its highest refresh rate while a session shows. A phone that slows
     * its screen for a calm picture adds a whole slow refresh to every frame's way to the glass.
     */
    private fun holdFastestRefresh(hold: Boolean) {
        // The view's display: Context.getDisplay() needs Android 11.
        val screen = window.decorView.display ?: return
        val current = screen.mode
        val fastest = screen.supportedModes
            ?.filter { it.physicalWidth == current.physicalWidth && it.physicalHeight == current.physicalHeight }
            ?.maxByOrNull { it.refreshRate }
        window.attributes = window.attributes.apply {
            preferredDisplayModeId = if (hold) fastest?.modeId ?: 0 else 0
        }
    }

    override fun onWorking(on: Boolean) {
        Log.d(JobAlerts.TAG, "working: $on")
        halo.setWorking(on && sessionLive)
    }

    override fun onJobDone(text: String, details: JSONObject) {
        val hiddenFor = SystemClock.elapsedRealtime() - hiddenAt
        val allowed = Notices.jobsAllowed(this)
        val decision = JobAlerts.decide(text, visible, hiddenFor, sessionLive, allowed)
        fun figure(key: String) = if (details.has(key)) details.optInt(key) else null
        val figures = JobAlerts.describe(figure("busySeconds"), figure("ranSeconds"), figure("quietSeconds"))
        val away = if (visible) "on screen" else "out of sight ${hiddenFor / 1000} s"
        Log.i(JobAlerts.TAG, "job finished ($figures), $away: ${decision.reason}")
        if (decision == JobAlerts.Decision.POST) Notices.jobDone(this, text)
    }

    override fun onJobWatch(details: JSONObject) {
        val event = details.optString("event")
        val rest = details.keys().asSequence().filter { it != "type" && it != "event" }.joinToString(" ") { "$it=${details.opt(it)}" }
        Log.i(JobAlerts.TAG, "viewer: $event $rest")
    }

    override fun onTock() = ticks.answer(SystemClock.elapsedRealtime())

    override fun onKeyboardMode(mode: KeyboardMode) {
        settings.keyboardMode = mode
        webView.keyboardMode = mode
        bridge.pushState()
    }

    override fun readClipboard(): String? {
        val clip = getSystemService(ClipboardManager::class.java).primaryClip ?: return null
        if (clip.itemCount == 0) return ""
        return clip.getItemAt(0).coerceToText(this)?.toString() ?: ""
    }

    override fun state(): JSONObject = JSONObject()
        .put("keyboard", webView.keyboardMode.wire)
        .put("watched", sessionLive)
        .put("nativeVideo", settings.nativeVideo)
        .put("arrayBuffers", Bridge.arrayBuffersSupported())
        .put("computers", true)
        .put("inSight", visible)

    // The session goes on behind the list; picking a computer there loads it here.
    override fun onShowComputers() {
        startActivity(Intent(this, SetupActivity::class.java))
    }

    override fun onVideoMessage(type: String, body: JSONObject) = nativeVideo.onMessage(type, body)

    override fun onVideoFrame(bytes: ByteArray) = nativeVideo.onFrame(bytes)

    private fun askForNotificationsOnce() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || settings.askedForNotifications) return
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) return
        settings.askedForNotifications = true
        askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    companion object {
        const val EXTRA_RELOAD = "dev.polter.viewer.RELOAD"
        private const val TICK_MS = 1000L
    }
}
