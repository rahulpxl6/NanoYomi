package yomi.host

import android.os.Handler
import android.os.Looper
import android.webkit.ConsoleMessage
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.ValueCallback
import android.webkit.WebView
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.PrintStream
import java.lang.reflect.InvocationHandler
import java.lang.reflect.Method
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/** Replies and the host's own requests to the app share stdout, one line at a time. */
object Protocol {
    lateinit var out: PrintStream
    private val lock = Any()
    fun send(line: String) = synchronized(lock) { out.println(line) }
}

/** Relays Android WebViews to the app's hidden WebKit views. Events run on the main Looper, like Android's callbacks. */
object WebViews {
    private val views = ConcurrentHashMap<Int, WebView>()
    private val nextId = AtomicInteger(1)
    private val callbacks = ConcurrentHashMap<Long, Pair<Int, ValueCallback<String>>>()
    private val nextCallback = AtomicLong(1)
    private val main by lazy { Handler(Looper.getMainLooper()) }
    private val javaBridge = Executors.newCachedThreadPool { Thread(it, "JavaBridge").apply { isDaemon = true } }

    private val presented = ConcurrentHashMap<Int, android.app.Dialog>()

    /** Shows [view] to the user. Closing the window cancels [dialog], like Back on Android. */
    fun present(view: WebView, dialog: android.app.Dialog) {
        presented[view.id] = dialog
        send("present", view.id) {}
    }

    fun dismissed(dialog: android.app.Dialog) {
        val id = presented.entries.firstOrNull { it.value === dialog }?.key ?: return
        presented.remove(id)
        send("unpresent", id) {}
    }

        /** Cookies the host stored go to WebKit too, since on Android the WebView and app share one store. */
    fun cookiesStored(url: String, setCookies: List<String>) {
        if (views.isEmpty() || setCookies.isEmpty()) return
        send("cookies", 0) {
            put("url", url)
            put("cookies", json(setCookies))
        }
    }

    fun register(view: WebView): Int = nextId.getAndIncrement().also { views[it] = view }
    fun unregister(view: WebView) {
        views.remove(view.id)
        presented.remove(view.id)
        callbacks.entries.removeIf { it.value.first == view.id }
    }
    fun callback(cb: ValueCallback<String>, viewId: Int = -1): Long = nextCallback.getAndIncrement().also { callbacks[it] = viewId to cb }

    fun cssWidth(v: WebView): Int = sizeOr(v.width, v.resources.displayMetrics.widthPixels, v)
    fun cssHeight(v: WebView): Int = sizeOr(v.height, v.resources.displayMetrics.heightPixels, v)
    private fun sizeOr(px: Int, fallback: Int, v: WebView): Int {
        val raw = v.resources.displayMetrics.density
        val density = if (raw.isFinite() && raw > 0f) raw else 1f
        return ((if (px > 0) px else fallback) / density).toInt()
    }

    fun json(map: Map<String, String>) = JsonObject(map.mapValues { JsonPrimitive(it.value) })
    fun json(list: List<String>) = JsonArray(list.map(::JsonPrimitive))

    fun send(op: String, view: Int, fields: JsonObjectBuilder.() -> Unit) {
        Protocol.send(buildJsonObject { put("wv", op); put("view", view); fields() }.toString())
    }

    fun onEvent(msg: JsonObject) {
        val viewId = (msg["view"] as? JsonPrimitive)?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.intOrNull ?: -1
        val view = views[viewId]
        fun s(k: String) = (msg[k] as? JsonPrimitive)?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.contentOrNull.orEmpty()
        when (s("wvEvent")) {
            "eval" -> {
                val cbId = (msg["cb"] as? JsonPrimitive)?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.contentOrNull?.toLongOrNull() ?: return
                val cb = callbacks.remove(cbId)?.second ?: return
                val valueEl = msg["value"]
                val value = if (valueEl == null || valueEl is kotlinx.serialization.json.JsonNull) {
                    "null"
                } else {
                    (valueEl as? JsonPrimitive)?.contentOrNull ?: valueEl.toString()
                }
                main.post { cb.onReceiveValue(value) }
            }
            "pageStarted" -> view?.let { v -> main.post { if (!v.destroyed) v.onPageStarted(s("url")) } }
            "pageFinished" -> view?.let { v -> main.post { if (!v.destroyed) v.onPageFinished(s("url")) } }
            "console" -> view?.let { v ->
                val level = runCatching { ConsoleMessage.MessageLevel.valueOf(s("level").uppercase(Locale.ROOT)) }.getOrDefault(ConsoleMessage.MessageLevel.LOG)
                val line = (msg["line"] as? JsonPrimitive)?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.intOrNull ?: 0
                main.post { if (!v.destroyed) v.onConsole(ConsoleMessage(s("message"), s("source"), line, level)) }
            }
            // A request the page made. Extensions watch these through shouldInterceptRequest.
            "request" -> view?.let { v ->
                val url = s("url")
                val method = s("method").ifEmpty { "GET" }
                val isMain = (msg["main"] as? JsonPrimitive)?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.booleanOrNull ?: false
                javaBridge.execute {
                    if (v.destroyed) return@execute
                    val request = object : android.webkit.WebResourceRequest {
                        override fun getUrl() = android.net.Uri.parse(url)
                        override fun isForMainFrame() = isMain
                        override fun isRedirect() = false
                        override fun hasGesture() = false
                        override fun getMethod() = method
                        override fun getRequestHeaders(): Map<String, String> = emptyMap()
                    }
                    val response = runCatching { v.getWebViewClient().shouldInterceptRequest(v, request) }
                        .onFailure { System.err.println("shouldInterceptRequest: $it") }
                        .getOrNull()
                    // Only fetch() waits for an answer. Stream response body through a temp file to avoid base64 OOM on stdout.
                    val id = (msg["id"] as? JsonPrimitive)?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.contentOrNull
                    if (id == null || v.destroyed) {
                        runCatching { response?.data?.close() }
                        return@execute
                    }
                    deliverIntercept(v.id, id, response)
                }
            }
            "call" -> view?.let { v ->
                val name = s("name")
                val method = s("method")
                val args = (msg["args"] as? JsonArray).orEmpty()
                enqueueBridgeCall(v) { callInterface(v, name, method, args) }
            }
            "message" -> view?.let { v ->
                val isMain = (msg["main"] as? JsonPrimitive)?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.booleanOrNull ?: true
                main.post { if (!v.destroyed) postMessage(v, s("name"), s("data"), s("origin"), isMain) }
            }
            "presentClosed" -> presented[viewId]?.let { d -> main.post { d.cancel() } }
            "gone" -> view?.let { v ->
                main.post {
                    if (v.destroyed) return@post
                    val crashed = (msg["crashed"] as? JsonPrimitive)?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.booleanOrNull ?: true
                    v.getWebViewClient().onRenderProcessGone(v, object : RenderProcessGoneDetail() {
                        override fun didCrash() = crashed
                        override fun rendererPriorityAtExit() = 0
                    })
                }
            }
        }
    }

    /** Streams intercepted responses via temp file instead of base64-over-stdout to avoid JVM heap OOM. */
    private fun deliverIntercept(viewId: Int, id: String, r: android.webkit.WebResourceResponse?) {
        if (r == null) {
            send("intercept", viewId) { put("id", id); put("pass", true) }
            return
        }
        val data = r.data
        if (data == null) {
            send("intercept", viewId) { put("id", id); put("error", true) }
            return
        }
        val file = writeInterceptFile(data)
        if (file == null) {
            send("intercept", viewId) { put("id", id); put("error", true) }
            return
        }
        val headers = mergeInterceptHeaders(r.responseHeaders, r.mimeType)
        send("intercept", viewId) {
            put("id", id)
            put("status", r.statusCode)
            put("reason", r.reasonPhrase ?: "OK")
            put("headers", json(headers))
            put("bodyFile", file.path)
        }
    }

    internal fun writeInterceptFile(data: java.io.InputStream, dir: File = wvInterceptDir(), maxBytes: Long = MAX_DOWNLOAD_BYTES): File? {
        var file: File? = null
        return try {
            data.use { input ->
                val created = File.createTempFile("wv-", ".bin", dir)
                file = created
                FileOutputStream(created).use { out ->
                    val buf = ByteArray(8192)
                    var total = 0L
                    while (true) {
                        val n = input.read(buf)
                        if (n < 0) break
                        total += n
                        if (total > maxBytes) throw IOException("intercepted response exceeded cap $maxBytes bytes")
                        out.write(buf, 0, n)
                    }
                }
                created
            }
        } catch (e: Throwable) {
            file?.delete()
            System.err.println("writeInterceptFile failed: $e")
            null
        }
    }

    internal fun mergeInterceptHeaders(raw: Map<String, String>?, mimeType: String?): Map<String, String> {
        val out = LinkedHashMap<String, String>()
        var hasContentType = false
        if (raw != null) {
            for ((k, v) in raw) {
                if (k.equals("Content-Type", ignoreCase = true)) {
                    if (!hasContentType && v.isNotBlank()) {
                        out[k] = v
                        hasContentType = true
                    }
                } else {
                    out[k] = v
                }
            }
        }
        if (!mimeType.isNullOrBlank() && !hasContentType) {
            out["Content-Type"] = mimeType
        }
        return out
    }

    /** Executes bridge calls strictly FIFO per WebView without holding a lock across extension callbacks. */
    internal fun enqueueBridgeCall(view: WebView, task: () -> Unit) {
        val start = synchronized(view.bridgeQueue) {
            view.bridgeQueue.addLast(Runnable(task))
            if (!view.bridgeRunning) {
                view.bridgeRunning = true
                true
            } else {
                false
            }
        }
        if (start) {
            javaBridge.execute {
                while (true) {
                    val next = synchronized(view.bridgeQueue) {
                        if (view.bridgeQueue.isEmpty()) {
                            view.bridgeRunning = false
                            return@execute
                        }
                        view.bridgeQueue.removeFirst()
                    }
                    try {
                        next.run()
                    } catch (e: Throwable) {
                        System.err.println("WebView bridge task failed: $e")
                    }
                }
            }
        }
    }

    /** A page called `window.<name>.<method>(...)` on an object added with addJavascriptInterface (serialized per view). */
    internal fun callInterface(view: WebView, name: String, method: String, args: List<JsonElement>) {
        if (view.destroyed) return
        val target = view.interfaces[name] ?: return
        val candidates = target.javaClass.methods.filter {
            it.name == method && it.parameterCount == args.size && it.isAnnotationPresent(JavascriptInterface::class.java)
        }
        if (candidates.isEmpty()) return
        val m = candidates.maxByOrNull { scoreOverload(it.parameterTypes, args) } ?: return
        try {
            m.isAccessible = true
            m.invoke(target, *m.parameterTypes.zip(args).map { (type, arg) -> convert(type, arg) }.toTypedArray())
        } catch (e: Throwable) {
            System.err.println("JavaScript interface $name.$method failed: $e")
        }
    }

    private fun scoreOverload(types: Array<Class<*>>, args: List<JsonElement>): Int {
        var score = 0
        for (i in types.indices) {
            val type = types[i]
            val arg = args[i]
            val isNull = arg is kotlinx.serialization.json.JsonNull
            val p = (arg as? JsonPrimitive)?.takeIf { !isNull }
            score += when {
                isNull && !type.isPrimitive -> 3
                p?.isString == true && type == String::class.java -> 5
                p != null && !p.isString && p.booleanOrNull != null && (type == Boolean::class.javaPrimitiveType || type == Boolean::class.javaObjectType) -> 5
                p != null && !p.isString && p.intOrNull != null && (type == Int::class.javaPrimitiveType || type == Int::class.javaObjectType) -> 5
                p != null && !p.isString && p.contentOrNull?.toLongOrNull() != null && (type == Long::class.javaPrimitiveType || type == Long::class.javaObjectType) -> 4
                p != null && !p.isString && p.contentOrNull?.toShortOrNull() != null && (type == Short::class.javaPrimitiveType || type == Short::class.javaObjectType) -> 4
                p != null && !p.isString && p.contentOrNull?.toByteOrNull() != null && (type == Byte::class.javaPrimitiveType || type == Byte::class.javaObjectType) -> 4
                p?.isString == true && p.contentOrNull?.length == 1 && (type == Char::class.javaPrimitiveType || type == Char::class.javaObjectType) -> 4
                p != null && !p.isString && p.contentOrNull?.toDoubleOrNull() != null && (type == Double::class.javaPrimitiveType || type == Double::class.javaObjectType) -> 3
                p != null && !p.isString && p.contentOrNull?.toFloatOrNull() != null && (type == Float::class.javaPrimitiveType || type == Float::class.javaObjectType) -> 2
                type == String::class.java -> 1
                else -> 0
            }
        }
        return score
    }

    private fun convert(type: Class<*>, arg: JsonElement): Any? {
        if (arg is kotlinx.serialization.json.JsonNull) {
            return when (type) {
                Int::class.javaPrimitiveType -> 0
                Long::class.javaPrimitiveType -> 0L
                Short::class.javaPrimitiveType -> 0.toShort()
                Byte::class.javaPrimitiveType -> 0.toByte()
                Char::class.javaPrimitiveType -> '\u0000'
                Double::class.javaPrimitiveType -> 0.0
                Float::class.javaPrimitiveType -> 0f
                Boolean::class.javaPrimitiveType -> false
                else -> null
            }
        }
        val p = arg as? JsonPrimitive
        return when (type) {
            String::class.java -> p?.contentOrNull ?: arg.toString()
            Int::class.javaPrimitiveType, Int::class.javaObjectType -> p?.contentOrNull?.toIntOrNull() ?: p?.contentOrNull?.toDoubleOrNull()?.toInt() ?: 0
            Long::class.javaPrimitiveType, Long::class.javaObjectType -> p?.contentOrNull?.toLongOrNull() ?: p?.contentOrNull?.toDoubleOrNull()?.toLong() ?: 0L
            Short::class.javaPrimitiveType, Short::class.javaObjectType -> p?.contentOrNull?.toShortOrNull() ?: 0.toShort()
            Byte::class.javaPrimitiveType, Byte::class.javaObjectType -> p?.contentOrNull?.toByteOrNull() ?: 0.toByte()
            Char::class.javaPrimitiveType, Char::class.javaObjectType -> p?.contentOrNull?.firstOrNull() ?: '\u0000'
            Double::class.javaPrimitiveType, Double::class.javaObjectType -> p?.contentOrNull?.toDoubleOrNull() ?: 0.0
            Float::class.javaPrimitiveType, Float::class.javaObjectType -> p?.contentOrNull?.toFloatOrNull() ?: 0f
            Boolean::class.javaPrimitiveType, Boolean::class.javaObjectType -> if (p != null && !p.isString) p.booleanOrNull ?: false else false
            else -> null
        }
    }

    /** A page posted to a web message listener. Hand it over like Chromium does. */
    private fun postMessage(view: WebView, name: String, data: String, origin: String, isMainFrame: Boolean) {
        if (view.destroyed) return
        val (rules, handler) = view.listeners[name] ?: return
        if (!rules.any { originMatches(it, origin) }) return
        val payload = InvocationHandler { _, m, _ ->
            when (m.name) {
                "getType" -> 0
                "getAsString" -> data
                "getAsArrayBuffer" -> data.toByteArray()
                else -> null
            }
        }
        val message = InvocationHandler { _, m, _ ->
            when (m.name) {
                "getMessagePayload" -> payload
                "getData" -> data
                "getPorts" -> emptyArray<InvocationHandler>()
                else -> null
            }
        }
        val reply = InvocationHandler { _, m, args ->
            if (m.name == "postMessage") {
                val text = args?.getOrNull(0) as? String ?: return@InvocationHandler null
                send("eval", view.id) {
                    put("script", "(() => { const o = window[${JsonPrimitive(name)}]; o && typeof o.onmessage === 'function' && o.onmessage({ data: ${JsonPrimitive(text)} }); })()")
                }
            }
            null
        }
        try {
            handler.invoke(null, ON_POST_MESSAGE, arrayOf(view, message, android.net.Uri.parse(origin), isMainFrame, reply))
        } catch (e: Throwable) {
            System.err.println("web message listener $name failed: $e")
            e.printStackTrace()
        }
    }

    private data class ParsedOrigin(val scheme: String, val host: String, val port: Int)

    private fun parsePort(raw: String): Int? {
        if (raw.isEmpty() || !raw.all { it in '0'..'9' }) return null
        val p = raw.toIntOrNull() ?: return null
        return p.takeIf { it in 1..65535 }
    }

    private fun parseOrigin(raw: String, allowPath: Boolean): ParsedOrigin? {
        val trimmed = raw.trim().trimEnd('/')
        val parts = trimmed.split("://", limit = 2)
        if (parts.size != 2) return null
        val scheme = parts[0].lowercase(Locale.ROOT)
        if (scheme.isEmpty()) return null
        val afterScheme = parts[1]
        if (!allowPath && afterScheme.indexOfAny(charArrayOf('/', '?', '#')) >= 0) return null
        val authority = afterScheme.substringBefore('/').substringBefore('?').substringBefore('#')
        if (authority.isEmpty() || '@' in authority) return null
        val defaultPort = when (scheme) {
            "http", "ws" -> 80
            "https", "wss" -> 443
            else -> -1
        }
        val (rawHost, port) = if (authority.startsWith("[")) {
            val end = authority.indexOf(']')
            if (end < 0) return null
            val h = authority.substring(0, end + 1).lowercase(Locale.ROOT)
            val rest = authority.substring(end + 1)
            val p = when {
                rest.isEmpty() -> defaultPort
                rest.startsWith(":") -> parsePort(rest.substring(1)) ?: return null
                else -> return null
            }
            val inner = h.substring(1, h.length - 1)
            val canon = eu.kanade.tachiyomi.network.DynamicDohDns.canonicalIpv6Literal(inner)?.let { "[$it]" } ?: return null
            canon to p
        } else {
            val colon = authority.lastIndexOf(':')
            if (colon >= 0) {
                val h = authority.substring(0, colon).lowercase(Locale.ROOT)
                val p = parsePort(authority.substring(colon + 1)) ?: return null
                h to p
            } else {
                authority.lowercase(Locale.ROOT) to defaultPort
            }
        }
        if (rawHost.isEmpty()) return null
        return ParsedOrigin(scheme, rawHost, port)
    }

    // Chromium's origin rules: "*", an origin, or a wildcard host like https://*.example.com.
    fun originMatches(rule: String, origin: String): Boolean {
        val cleanRule = rule.trim()
        if (cleanRule == "*") return true
        val o = parseOrigin(origin, allowPath = true) ?: return false
        val r = parseOrigin(cleanRule, allowPath = false) ?: return false
        if (o.scheme != r.scheme || o.port != r.port) return false
        if (!r.host.startsWith("*.")) return r.host == o.host
        val base = r.host.removePrefix("*.")
        if (base.isEmpty() || '.' !in base || base.startsWith(".")) return false
        return o.host == base || (o.host.endsWith(".$base") && o.host.length > base.length + 1 && !o.host.startsWith("."))
    }

    internal fun wvInterceptDir(): File = File(android.app.Application().cacheDir, "wv-intercept").apply { mkdirs() }

    private interface WebMessageListener {
        fun onPostMessage(view: WebView, message: InvocationHandler, sourceOrigin: android.net.Uri, isMainFrame: Boolean, replyProxy: InvocationHandler)
    }

    private val ON_POST_MESSAGE: Method = WebMessageListener::class.java.methods.first { it.name == "onPostMessage" }
}
