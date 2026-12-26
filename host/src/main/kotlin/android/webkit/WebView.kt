package android.webkit

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.view.MotionEvent
import android.view.ViewGroup
import yomi.host.WebViews
import kotlinx.serialization.json.put
import java.lang.reflect.InvocationHandler
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger

/** Android's WebView, backed by a hidden WebKit view in Nano. shouldInterceptRequest is never called. */
open class WebView(context: Context?) : ViewGroup(context) {
    internal val id: Int = WebViews.register(this)
    private val settings = WebSettings()
    private var client: WebViewClient = WebViewClient()
    private var chromeClient: WebChromeClient? = null
    internal val interfaces = ConcurrentHashMap<String, Any>()
    internal val listeners = ConcurrentHashMap<String, Pair<List<String>, InvocationHandler>>()
    internal val bridgeQueue = ArrayDeque<Runnable>()
    internal var bridgeRunning = false
    private val stateLock = Any()
    private val nextScript = AtomicInteger(1)
    @Volatile internal var destroyed = false
    @Volatile private var url: String? = null
    private var sentSettings: String? = null

    init {
        WebViews.send("create", id) {
            put("width", WebViews.cssWidth(this@WebView))
            put("height", WebViews.cssHeight(this@WebView))
        }
    }

    open fun getSettings(): WebSettings = settings
    open fun setWebViewClient(client: WebViewClient) { this.client = client }
    open fun getWebViewClient(): WebViewClient = client
    open fun setWebChromeClient(client: WebChromeClient?) { chromeClient = client }
    open fun getWebChromeClient(): WebChromeClient? = chromeClient
    open fun getUrl(): String? = url
    open fun getOriginalUrl(): String? = url
    open fun getTitle(): String? = null
    open fun getProgress(): Int = 100

    /** User agent and image blocking apply from the next load, as on Android. */
    private fun syncSettings() {
        val ua = settings.userAgentString
        val images = !settings.imagesBlocked()
        val key = "$ua|$images"
        if (key == sentSettings) return
        sentSettings = key
        WebViews.send("settings", id) {
            put("userAgent", ua)
            put("images", images)
        }
    }

    open fun loadUrl(url: String) = loadUrl(url, emptyMap())

    open fun loadUrl(url: String, additionalHttpHeaders: Map<String, String>) {
        if (destroyed) return
        syncSettings()
        this.url = url
        WebViews.send("load", id) {
            put("url", url)
            put("headers", WebViews.json(additionalHttpHeaders))
        }
    }

    open fun loadData(data: String, mimeType: String?, encoding: String?) = loadDataWithBaseURL("about:blank", data, mimeType, encoding, null)

    open fun loadDataWithBaseURL(baseUrl: String?, data: String, mimeType: String?, encoding: String?, historyUrl: String?) {
        if (destroyed) return
        syncSettings()
        val safeBase = baseUrl?.takeIf { it.isNotBlank() } ?: "about:blank"
        url = safeBase
        val html = decodeLoadData(data, mimeType, encoding)
        WebViews.send("loadHtml", id) {
            put("baseUrl", safeBase)
            put("html", html)
            if (!mimeType.isNullOrBlank()) put("mimeType", mimeType)
        }
    }

    private fun decodeLoadData(data: String, mimeType: String?, encoding: String?): String {
        val charset = mimeType?.split(';')?.drop(1)
            ?.map { it.trim() }
            ?.firstOrNull { it.startsWith("charset=", ignoreCase = true) }
            ?.substringAfter('=')
            ?.trim()
            ?.trim('"', '\'')
            ?.let { runCatching { java.nio.charset.Charset.forName(it) }.getOrNull() }
            ?: Charsets.UTF_8
        val raw = if (encoding.equals("base64", ignoreCase = true)) {
            runCatching { String(java.util.Base64.getMimeDecoder().decode(data), charset) }.getOrDefault("")
        } else {
            data
        }
        val cleanMime = mimeType?.substringBefore(';')?.trim()?.lowercase(java.util.Locale.ROOT)
        return if (cleanMime == "text/plain") {
            val escaped = raw.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
            "<!doctype html><html><body><pre>$escaped</pre></body></html>"
        } else {
            raw
        }
    }

    open fun reload() { url?.let { loadUrl(it) } }
    open fun stopLoading() { if (!destroyed) WebViews.send("stop", id) {} }
    open fun canGoBack(): Boolean = false
    open fun goBack() {}
    open fun clearCache(includeDiskFiles: Boolean) {}
    open fun clearHistory() {}
    open fun clearFormData() {}
    open fun onPause() {}
    open fun onResume() {}
    open fun pauseTimers() {}
    open fun resumeTimers() {}

    open fun evaluateJavascript(script: String, resultCallback: ValueCallback<String>?) {
        if (destroyed) return
        val cb = resultCallback?.let { WebViews.callback(it, id) }
        WebViews.send("eval", id) {
            put("script", script)
            if (cb != null) put("cb", cb)
        }
    }

    open fun addJavascriptInterface(obj: Any, name: String) {
        val shouldSend = synchronized(stateLock) {
            if (destroyed) false else {
                interfaces[name] = obj
                true
            }
        }
        if (shouldSend) WebViews.send("addInterface", id) { put("name", name) }
    }

    open fun removeJavascriptInterface(name: String) {
        val removed = synchronized(stateLock) {
            val had = interfaces.remove(name) != null
            had && !destroyed
        }
        if (removed) WebViews.send("removeInterface", id) { put("name", name) }
    }

    /** Taps go to the page at the same spot, scaled from device pixels to CSS pixels. */
    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        if (destroyed) return false
        val rawDensity = resources.displayMetrics.density
        val density = if (rawDensity.isFinite() && rawDensity > 0f) rawDensity else 1f
        WebViews.send("touch", id) {
            put("action", event.actionMasked)
            put("x", event.x / density)
            put("y", event.y / density)
        }
        return true
    }

    /** Reported once the next frame could have drawn. The page never paints on screen here. */
    open fun postVisualStateCallback(requestId: Long, callback: VisualStateCallback) {
        Handler(Looper.getMainLooper()).postDelayed({ if (!destroyed) callback.onComplete(requestId) }, 32)
    }

    override fun onSizeChanged(width: Int, height: Int) {
        if (destroyed || width <= 0 || height <= 0) return
        WebViews.send("resize", id) {
            put("width", WebViews.cssWidth(this@WebView))
            put("height", WebViews.cssHeight(this@WebView))
        }
    }

    open fun destroy() {
        val shouldSend = synchronized(stateLock) {
            if (destroyed) false else {
                destroyed = true
                interfaces.clear()
                listeners.clear()
                chromeClient = null
                client = WebViewClient()
                true
            }
        }
        if (!shouldSend) return
        WebViews.send("destroy", id) {}
        WebViews.unregister(this)
    }

    /** A script for the start of every matching document, from the support-library glue. */
    internal fun addDocumentStartScript(script: String, rules: List<String>): Int {
        if (destroyed) return -1
        val scriptId = nextScript.getAndIncrement()
        WebViews.send("addScript", id) {
            put("script", script)
            put("rules", WebViews.json(rules))
        }
        return scriptId
    }

    internal fun addMessageListener(name: String, rules: List<String>, handler: InvocationHandler) {
        val shouldSend = synchronized(stateLock) {
            if (destroyed) false else {
                listeners[name] = rules to handler
                true
            }
        }
        if (shouldSend) WebViews.send("addListener", id) { put("name", name) }
    }

    internal fun removeMessageListener(name: String) {
        val removed = synchronized(stateLock) {
            val had = listeners.remove(name) != null
            had && !destroyed
        }
        if (removed) WebViews.send("removeListener", id) { put("name", name) }
    }

    internal fun onPageStarted(url: String) { this.url = url; client.onPageStarted(this, url, null) }
    internal fun onPageFinished(url: String) { this.url = url; client.onPageFinished(this, url) }
    internal fun onConsole(message: ConsoleMessage) {
        if (chromeClient?.onConsoleMessage(message) != true) android.util.Log.d("WebView", message.message())
    }

    abstract class VisualStateCallback {
        abstract fun onComplete(requestId: Long)
    }

    companion object {
        @JvmStatic fun getWebViewClassLoader(): ClassLoader = WebView::class.java.classLoader
        @JvmStatic fun setWebContentsDebuggingEnabled(enabled: Boolean) {}
        @JvmStatic fun setDataDirectorySuffix(suffix: String) {}
        @JvmStatic fun getCurrentWebViewPackage(): Any? = null
    }
}
