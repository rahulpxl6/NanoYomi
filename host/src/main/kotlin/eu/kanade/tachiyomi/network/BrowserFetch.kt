package eu.kanade.tachiyomi.network

import android.app.Application
import android.webkit.JavascriptInterface
import android.webkit.WebView
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.Headers
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaTypeOrNull
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.Buffer
import okio.BufferedSource
import okio.buffer
import okio.source
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.get
import java.io.File
import java.io.FileOutputStream
import java.io.FilterInputStream
import java.io.IOException
import java.util.Base64
import java.util.Locale
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

internal const val BROWSER_FETCH_PASSED_JS = """(() => {
  const title = (document.title || '').toLowerCase();
  const hasChallenge = /just a moment|attention required|un instant|checking your browser/.test(title)
    || !!document.querySelector('#challenge-form, #challenge-running, #challenge-stage, #cf-challenge-running, #cf-please-wait, .cf-browser-verification, [name="cf-turnstile-response"]');
  if (document.readyState !== 'complete' || hasChallenge) return 'pending';
  if (!/^https?:/.test(location.href || '')) return 'pending';
  const ct = (document.contentType || '').toLowerCase();
  if (ct.includes('json') || ct.includes('xml') || ct.startsWith('text/plain')) return 'ready';
  if (document.body && (document.body.innerText.trim().length > 0 || document.body.children.length > 0)) return 'ready';
  return 'blank';
})()"""

/** What a page can't set on fetch(), or must not: the browser owns these. */
private val BROWSER_HEADERS = setOf(
    "host", "user-agent", "cookie", "referer", "origin", "content-length", "accept-encoding", "connection", "keep-alive",
    "te", "trailer", "transfer-encoding", "upgrade", "via", "expect", "date", "dnt",
)

/** What fetch() gives back already decoded, so these would be wrong on the response we build. */
private val DECODED_HEADERS = setOf("content-encoding", "content-length", "transfer-encoding")

private const val MAX_SESSIONS = 3
private const val IDLE_TTL_MS = 3L * 60_000L
private const val MAX_RESPONSE_BYTES = 64L * 1024 * 1024
private const val STREAM_CHUNK_BYTES = 64 * 1024
private const val BLANK_PASS_TICKS = 3

/** Sites that refuse OkHttp even after the browser passes their check get their requests run as fetch() in a hidden browser view. */
object BrowserFetch {
    internal interface ViewHandle {
        val origin: String
        val lastUsedMs: Long
        val activeRequests: Int
        var asked: Boolean
        fun isDestroyed(): Boolean
        fun markUsed(now: Long)
        fun beginRequest(now: Long)
        fun endRequest(now: Long)
        fun awaitReady(timeoutMs: Long)
        fun eval(script: String)
        fun showInteractive()
        fun destroy()
    }

    internal data class PreparedRequest(
        val id: Int,
        val url: String,
        val method: String,
        val headersJson: String,
        val referrer: String?,
        val bodyBase64: String?,
    )

    private class PendingTransfer(
        val sessionOrigin: String,
        val future: CompletableFuture<FetchResult> = CompletableFuture(),
    ) {
        private val lock = Any()
        private var status: Int = 200
        private var headersJson: String = "[]"
        private var file: File? = null
        private var out: FileOutputStream? = null
        private var written: Long = 0L
        private var finished = false

        fun start(status: Int, headersJson: String, dir: File) {
            synchronized(lock) {
                if (finished || out != null) return
                this.status = status
                this.headersJson = headersJson
                val f = File.createTempFile("bf-", ".bin", dir)
                file = f
                out = FileOutputStream(f)
            }
        }

        fun appendChunk(b64: String) {
            val bytes = if (b64.isEmpty()) ByteArray(0) else Base64.getDecoder().decode(b64)
            synchronized(lock) {
                if (finished) return
                val stream = out ?: throw IOException("BrowserFetch chunk received before start")
                if (written + bytes.size > MAX_RESPONSE_BYTES) {
                    failLocked(IOException("The response exceeded the $MAX_RESPONSE_BYTES-byte browser fetch cap"))
                    return
                }
                if (bytes.isNotEmpty()) {
                    stream.write(bytes)
                    written += bytes.size
                }
            }
        }

        fun finish() {
            val result: FetchResult? = synchronized(lock) {
                if (finished) return
                finished = true
                runCatching { out?.close() }
                out = null
                val f = file
                file = null
                if (f == null) {
                    FetchResult.Error("BrowserFetch finished without response start")
                } else {
                    activeBodyFiles += f
                    FetchResult.Ok(status, headersJson, f, written)
                }
            }
            if (result != null) future.complete(result)
        }

        fun fail(message: String) {
            val err = IOException(message)
            synchronized(lock) {
                if (finished) return
                failLocked(err)
            }
        }

        private fun failLocked(err: IOException) {
            finished = true
            runCatching { out?.close() }
            out = null
            file?.delete()
            file = null
            future.completeExceptionally(err)
        }

        fun cancel(reason: String) {
            fail(reason)
        }
    }

    private sealed class FetchResult {
        data class Ok(val status: Int, val headersJson: String, val bodyFile: File, val length: Long) : FetchResult()
        data class Error(val message: String) : FetchResult()
    }

    private val hosts = ConcurrentHashMap.newKeySet<String>()
    private val sessionsLock = Any()
    private val sessions = LinkedHashMap<String, ViewHandle>()
    private val creatingOrigins = HashSet<String>()
    private var clearGen = 0L
    private val activeBodyFiles = ConcurrentHashMap.newKeySet<File>()
    private val sweeperRunning = AtomicBoolean(false)
    private val replies = ConcurrentHashMap<Int, PendingTransfer>()
    private val nextId = AtomicInteger(1)

    @Volatile internal var clock: () -> Long = System::currentTimeMillis
    @Volatile internal var maxSessions: Int = MAX_SESSIONS
    @Volatile internal var idleTtlMs: Long = IDLE_TTL_MS
    @Volatile internal var sessionFactory: (host: String, origin: String) -> ViewHandle = { host, origin ->
        RealSession(host, origin, "$origin/")
    }

    internal fun cacheDir(): File = File(Application().cacheDir, "browser-fetch").apply { mkdirs() }

    internal fun normalizeHost(host: String): String =
        host.trim().trimEnd('.').lowercase(Locale.ROOT)

    internal fun originOf(url: HttpUrl): String {
        val scheme = url.scheme.lowercase(Locale.ROOT)
        val rawHost = url.host.lowercase(Locale.ROOT)
        val host = if (':' in rawHost && !rawHost.startsWith("[")) "[$rawHost]" else rawHost
        val port = if (url.port == HttpUrl.defaultPort(scheme)) "" else ":${url.port}"
        return "$scheme://$host$port"
    }

    fun add(host: String) {
        val normalized = normalizeHost(host)
        if (normalized.isNotEmpty()) hosts += normalized
    }

    fun remove(host: String): Boolean {
        val normalized = normalizeHost(host)
        return hosts.remove(normalized)
    }

    fun handles(host: String): Boolean = normalizeHost(host) in hosts

    fun hosts(): List<String> = hosts.sorted()

    /** Closes all live browser-fetch views, cancels in-flight transfers, deletes orphan temp files, and clears registered hosts. */
    fun clear(): Int {
        val removedHosts = hosts.size
        hosts.clear()
        val toDestroy: List<ViewHandle>
        synchronized(sessionsLock) {
            clearGen += 1
            toDestroy = sessions.values.toList()
            sessions.clear()
        }
        replies.values.forEach { it.cancel("Browser fetch sessions were reset") }
        replies.clear()
        toDestroy.forEach { runCatching { it.destroy() } }
        runCatching {
            cacheDir().listFiles()?.forEach { f ->
                if (f !in activeBodyFiles) f.delete()
            }
        }
        return removedHosts + toDestroy.size
    }

    internal fun evictIdle(now: Long = clock()): Int {
        val toDestroy = mutableListOf<ViewHandle>()
        synchronized(sessionsLock) {
            val it = sessions.entries.iterator()
            while (it.hasNext()) {
                val entry = it.next().value
                if (entry.activeRequests == 0 && now - entry.lastUsedMs >= idleTtlMs) {
                    toDestroy += entry
                    it.remove()
                }
            }
        }
        toDestroy.forEach { s ->
            cancelTransfersFor(s.origin, "Browser fetch session expired")
            runCatching { s.destroy() }
        }
        return toDestroy.size
    }

    internal fun sessionCount(): Int = synchronized(sessionsLock) { sessions.size }

    private fun cancelTransfersFor(origin: String, reason: String) {
        val it = replies.entries.iterator()
        while (it.hasNext()) {
            val entry = it.next()
            if (entry.value.sessionOrigin == origin) {
                entry.value.cancel(reason)
                it.remove()
            }
        }
    }

    private fun ensureSweeper() {
        if (!sweeperRunning.compareAndSet(false, true)) return
        Thread {
            try {
                while (true) {
                    val empty = synchronized(sessionsLock) { sessions.isEmpty() }
                    if (empty) break
                    Thread.sleep(minOf(30_000L, maxOf(100L, idleTtlMs / 2)))
                    evictIdle()
                }
            } catch (_: InterruptedException) {
            } finally {
                sweeperRunning.set(false)
                // Re-arm if a session appeared right as we exited.
                if (synchronized(sessionsLock) { sessions.isNotEmpty() }) ensureSweeper()
            }
        }.apply {
            isDaemon = true
            name = "browser-fetch-sweeper"
        }.start()
    }

    private fun isSessionActive(origin: String, session: ViewHandle): Boolean =
        !session.isDestroyed() && synchronized(sessionsLock) { sessions[origin] === session }

    private fun acquireSession(host: String, origin: String): ViewHandle {
        val toDestroy = mutableListOf<ViewHandle>()
        while (true) {
            val now = clock()
            var shouldCreate = false
            var genAtStart = 0L
            var tooMany = false
            val existing = synchronized(sessionsLock) {
                val expired = sessions.entries.iterator()
                while (expired.hasNext()) {
                    val s = expired.next().value
                    if (s.activeRequests == 0 && now - s.lastUsedMs >= idleTtlMs) {
                        toDestroy += s
                        expired.remove()
                    }
                }
                sessions[origin]?.let { found ->
                    found.beginRequest(now)
                    return@synchronized found
                }
                if (origin in creatingOrigins) {
                    return@synchronized null
                }
                while (sessions.size + creatingOrigins.size >= maxSessions) {
                    val victim = sessions.entries
                        .filter { it.value.activeRequests == 0 }
                        .minByOrNull { it.value.lastUsedMs }
                    if (victim == null) {
                        tooMany = true
                        return@synchronized null
                    }
                    toDestroy += victim.value
                    sessions.remove(victim.key)
                }
                creatingOrigins += origin
                genAtStart = clearGen
                shouldCreate = true
                null
            }
            // Destroy expired/evicted sessions even if throwing "Too many active...".
            toDestroy.forEach { s ->
                cancelTransfersFor(s.origin, "Browser fetch session evicted")
                runCatching { s.destroy() }
            }
            toDestroy.clear()
            if (tooMany) throw IOException("Too many active browser-fetch sessions (limit $maxSessions)")
            if (existing != null) return existing
            if (!shouldCreate) {
                Thread.sleep(25)
                continue
            }
            val created = try {
                sessionFactory(host, origin)
            } catch (e: Throwable) {
                synchronized(sessionsLock) { creatingOrigins.remove(origin) }
                throw e
            }
            var clearedDuringCreate = false
            val winner = synchronized(sessionsLock) {
                creatingOrigins.remove(origin)
                if (clearGen != genAtStart) {
                    clearedDuringCreate = true
                    return@synchronized null
                }
                sessions[origin]?.let {
                    it.beginRequest(clock())
                    return@synchronized it
                }
                created.beginRequest(clock())
                sessions[origin] = created
                created
            }
            if (clearedDuringCreate || winner == null) {
                runCatching { created.destroy() }
                throw IOException("Browser fetch sessions were reset during initialization")
            }
            if (winner !== created) runCatching { created.destroy() }
            ensureSweeper()
            return winner
        }
    }

    private fun removeAndDestroy(origin: String, session: ViewHandle, reason: String) {
        val removed = synchronized(sessionsLock) {
            if (sessions[origin] === session) {
                sessions.remove(origin)
                true
            } else {
                false
            }
        }
        if (removed) {
            cancelTransfersFor(origin, reason)
            runCatching { session.destroy() }
        }
    }

    class Bridge {
        @JavascriptInterface
        fun done(id: Int, json: String) {
            val transfer = replies.remove(id) ?: return
            runCatching {
                val o = Json.parseToJsonElement(json).jsonObject
                o["error"]?.let {
                    transfer.fail(it.jsonPrimitive.content)
                    return
                }
                val status = o["status"]!!.jsonPrimitive.content.toInt()
                val headersJson = o["headers"]?.toString() ?: "[]"
                val bodyB64 = o["body"]?.jsonPrimitive?.content.orEmpty()
                transfer.start(status, headersJson, cacheDir())
                if (bodyB64.isNotEmpty()) transfer.appendChunk(bodyB64)
                transfer.finish()
            }.onFailure { transfer.fail(it.message ?: it.toString()) }
        }

        @JavascriptInterface
        fun start(id: Int, status: Int, headersJson: String) {
            val transfer = replies[id] ?: return
            runCatching { transfer.start(status, headersJson, cacheDir()) }
                .onFailure {
                    replies.remove(id)
                    transfer.fail(it.message ?: "Failed to open browser fetch buffer")
                }
        }

        @JavascriptInterface
        fun chunk(id: Int, b64: String) {
            val transfer = replies[id] ?: return
            runCatching { transfer.appendChunk(b64) }
                .onFailure {
                    replies.remove(id)
                    transfer.fail(it.message ?: "Failed to decode browser fetch chunk")
                }
        }

        @JavascriptInterface
        fun end(id: Int) {
            val transfer = replies[id] ?: return
            try {
                transfer.finish()
            } finally {
                replies.remove(id, transfer)
            }
        }

        @JavascriptInterface
        fun error(id: Int, message: String) {
            replies.remove(id)?.fail(message)
        }
    }

    /** One view per origin. It opens the site's front page and waits for it to stop being a check, then fetch() runs from there. */
    private class RealSession(host: String, override val origin: String, start: String) : ViewHandle {
        val view = WebView(Application())
        val ready = CompletableFuture<Unit>()
        private val destroyed = AtomicBoolean(false)
        private val active = AtomicInteger(0)
        @Volatile private var activeDialog: android.app.Dialog? = null
        @Volatile override var lastUsedMs: Long = clock()
        @Volatile override var asked: Boolean = false
        override val activeRequests: Int get() = active.get()

        init {
            view.getSettings().setUserAgentString(
                Injekt.get<NetworkHelper>().userAgents.forHost(host) ?: NetworkHelper.USER_AGENT,
            )
            view.addJavascriptInterface(Bridge(), "NanoFetch")
            view.loadUrl(start)
            Thread {
                var blankTicks = 0
                repeat(40) {
                    if (destroyed.get()) return@Thread
                    val answer = CompletableFuture<String>()
                    view.evaluateJavascript(BROWSER_FETCH_PASSED_JS) { answer.complete(it) }
                    val state = runCatching { answer.get(5, TimeUnit.SECONDS) }.getOrNull()?.trim('"')
                    when (state) {
                        "ready" -> {
                            ready.complete(Unit)
                            return@Thread
                        }
                        "blank" -> {
                            blankTicks += 1
                            if (blankTicks >= BLANK_PASS_TICKS) {
                                ready.complete(Unit)
                                return@Thread
                            }
                        }
                        else -> blankTicks = 0
                    }
                    Thread.sleep(1000)
                }
                ready.completeExceptionally(IOException("$origin didn't pass its check in the browser"))
            }.apply { isDaemon = true }.start()
        }

        override fun isDestroyed(): Boolean = destroyed.get()

        override fun markUsed(now: Long) {
            lastUsedMs = now
        }

        override fun beginRequest(now: Long) {
            active.incrementAndGet()
            lastUsedMs = now
        }

        override fun endRequest(now: Long) {
            active.updateAndGet { if (it > 0) it - 1 else 0 }
            lastUsedMs = now
        }

        override fun awaitReady(timeoutMs: Long) {
            ready.get(timeoutMs, TimeUnit.MILLISECONDS)
        }

        override fun eval(script: String) {
            view.evaluateJavascript(script, null)
        }

        override fun showInteractive() {
            if (destroyed.get()) return
            val closed = java.util.concurrent.CountDownLatch(1)
            val dialog = android.app.Dialog(Application())
            activeDialog = dialog
            dialog.setOnDismissListener { closed.countDown() }
            dialog.setContentView(view)
            if (destroyed.get()) {
                activeDialog = null
                return
            }
            try {
                dialog.show()
                if (!destroyed.get()) {
                    closed.await(5, TimeUnit.MINUTES)
                }
            } finally {
                activeDialog = null
                runCatching { dialog.dismiss() }
            }
        }

        override fun destroy() {
            if (destroyed.compareAndSet(false, true)) {
                ready.completeExceptionally(IOException("Browser fetch session closed"))
                runCatching { activeDialog?.dismiss() }
                runCatching { view.destroy() }
            }
        }
    }

    fun fetch(req: Request): Response {
        val origin = originOf(req.url)
        val session = acquireSession(req.url.host, origin)
        return try {
            // Serialize RequestBody inside try/finally so failures never leak activeRequests.
            val prepared = prepare(req, origin)
            try {
                session.awaitReady(60_000L)
            } catch (e: Exception) {
                removeAndDestroy(origin, session, "Browser fetch failed to initialize")
                throw IOException(e.cause?.message ?: "The browser didn't open $origin", e)
            }
            val first = send(session, req, prepared)
            if (first.code != 403 || session.asked) {
                first
            } else {
                first.close()
                session.asked = true
                session.showInteractive()
                if (!isSessionActive(origin, session)) {
                    throw IOException("Browser fetch session was closed during verification")
                }
                val retry = prepared.copy(id = nextId.getAndIncrement())
                send(session, req, retry)
            }
        } finally {
            session.endRequest(clock())
        }
    }

    private fun send(session: ViewHandle, req: Request, prepared: PreparedRequest): Response {
        val transfer = PendingTransfer(session.origin)
        replies[prepared.id] = transfer
        try {
            session.eval(script(prepared))
            val result = transfer.future.get(60, TimeUnit.SECONDS)
            return toResponse(req, result)
        } catch (e: java.util.concurrent.TimeoutException) {
            transfer.cancel("The browser took too long to fetch ${req.url}")
            if (transfer.future.isDone) {
                runCatching {
                    (transfer.future.getNow(null) as? FetchResult.Ok)?.bodyFile?.let { f ->
                        activeBodyFiles.remove(f)
                        f.delete()
                    }
                }
            }
            throw IOException("The browser took too long to fetch ${req.url}", e)
        } catch (e: java.util.concurrent.ExecutionException) {
            val cause = e.cause
            throw if (cause is IOException) cause else IOException(cause?.message ?: "Browser fetch failed", cause)
        } finally {
            replies.remove(prepared.id)
        }
    }

    internal fun safeReferrer(raw: String?, sessionOrigin: String): String? {
        if (raw.isNullOrBlank() || raw.any { it == '\r' || it == '\n' }) return null
        val parsed = raw.trim().toHttpUrlOrNull() ?: return null
        if (parsed.scheme != "http" && parsed.scheme != "https") return null
        if (parsed.username.isNotEmpty() || parsed.password.isNotEmpty()) return null
        val sessionParsed = sessionOrigin.toHttpUrlOrNull() ?: return null
        // Never leak HTTPS referrer to an HTTP document origin.
        if (parsed.scheme == "https" && sessionParsed.scheme == "http") return null
        // Fetch API only accepts same-origin `referrer` values against the page's origin (not req.url's origin).
        return if (originOf(parsed) == originOf(sessionParsed)) {
            parsed.newBuilder().fragment(null).build().toString()
        } else {
            null
        }
    }

    internal fun prepare(req: Request, sessionOrigin: String, id: Int = nextId.getAndIncrement()): PreparedRequest {
        val headers = buildJsonObject {
            req.headers.forEach { (k, v) ->
                val lower = k.lowercase(Locale.ROOT)
                if (lower !in BROWSER_HEADERS && !lower.startsWith("sec-") && !lower.startsWith("proxy-")) put(k, v)
            }
            req.body?.contentType()?.let { if (req.header("Content-Type") == null) put("Content-Type", it.toString()) }
        }.toString()
        val bodyBase64 = req.body?.let {
            val buf = Buffer()
            it.writeTo(buf)
            Base64.getEncoder().encodeToString(buf.readByteArray())
        }
        return PreparedRequest(
            id = id,
            url = req.url.toString(),
            method = req.method,
            headersJson = headers,
            referrer = safeReferrer(req.header("Referer"), sessionOrigin),
            bodyBase64 = bodyBase64,
        )
    }

    internal fun script(id: Int, req: Request, origin: String): String = script(prepare(req, origin, id))

    internal fun script(prepared: PreparedRequest): String {
        val bodyExpr = if (prepared.bodyBase64 == null) {
            "undefined"
        } else {
            "Uint8Array.from(atob(${JsonPrimitive(prepared.bodyBase64)}), c => c.charCodeAt(0))"
        }
        val refPart = if (prepared.referrer != null) {
            "referrer: ${JsonPrimitive(prepared.referrer)}, referrerPolicy: 'strict-origin-when-cross-origin', "
        } else {
            "referrerPolicy: 'strict-origin-when-cross-origin', "
        }
        return """(async () => {
  const b = window.NanoFetch;
  const id = ${prepared.id};
  const MAX = $MAX_RESPONSE_BYTES;
  const CHUNK = $STREAM_CHUNK_BYTES;
  const emit = (u8) => {
    for (let off = 0; off < u8.length; off += CHUNK) {
      const slice = u8.subarray(off, Math.min(off + CHUNK, u8.length));
      let s = '';
      for (let i = 0; i < slice.length; i += 0x8000) s += String.fromCharCode.apply(null, slice.subarray(i, i + 0x8000));
      b.chunk(id, btoa(s));
    }
  };
  try {
    const r = await fetch(${JsonPrimitive(prepared.url)}, { method: ${JsonPrimitive(prepared.method)}, headers: ${prepared.headersJson}, credentials: 'include', ${refPart}body: $bodyExpr });
    const cl = Number(r.headers.get('content-length') || 0);
    if (Number.isFinite(cl) && cl > MAX) return b.error(id, 'The response exceeded the ' + MAX + '-byte browser fetch cap');
    b.start(id, r.status, JSON.stringify([...r.headers]));
    if (r.body && typeof r.body.getReader === 'function') {
      const reader = r.body.getReader();
      let total = 0;
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        total += value.byteLength;
        if (total > MAX) { try { await reader.cancel(); } catch (e) {} return b.error(id, 'The response exceeded the ' + MAX + '-byte browser fetch cap'); }
        emit(value);
      }
    } else {
      const buf = new Uint8Array(await r.arrayBuffer());
      if (buf.length > MAX) return b.error(id, 'The response exceeded the ' + MAX + '-byte browser fetch cap');
      emit(buf);
    }
    b.end(id);
  } catch (e) { b.error(id, String(e)); }
})()"""
    }

    private fun toResponse(req: Request, result: FetchResult): Response = when (result) {
        is FetchResult.Error -> throw IOException(result.message)
        is FetchResult.Ok -> try {
            val headers = parseHeaders(result.headersJson)
            val contentType = headers["Content-Type"]?.toMediaTypeOrNull()
            Response.Builder()
                .request(req)
                .protocol(Protocol.HTTP_1_1)
                .code(result.status)
                .message("")
                .headers(headers)
                .body(TempFileResponseBody(result.bodyFile, result.length, contentType))
                .build()
        } catch (e: Throwable) {
            activeBodyFiles.remove(result.bodyFile)
            result.bodyFile.delete()
            throw e
        }
    }

    private fun parseHeaders(headersJson: String): Headers = Headers.Builder().apply {
        Json.parseToJsonElement(headersJson).jsonArray.forEach { pair ->
            val (k, v) = pair.jsonArray.map { it.jsonPrimitive.content }
            if (k.lowercase(Locale.ROOT) !in DECODED_HEADERS) add(k, v)
        }
    }.build()

    private class TempFileResponseBody(
        private val file: File,
        private val length: Long,
        private val mediaType: okhttp3.MediaType?,
    ) : ResponseBody() {
        private val closed = AtomicBoolean(false)
        @Volatile private var streamOpened = false
        init { activeBodyFiles += file }
        private val stream: BufferedSource by lazy {
            streamOpened = true
            val deleting = object : FilterInputStream(file.inputStream()) {
                override fun close() {
                    try {
                        super.close()
                    } finally {
                        if (closed.compareAndSet(false, true)) {
                            activeBodyFiles.remove(file)
                            file.delete()
                        }
                    }
                }
            }
            deleting.source().buffer()
        }

        override fun contentType(): okhttp3.MediaType? = mediaType
        override fun contentLength(): Long = length
        override fun source(): BufferedSource = stream
        override fun close() {
            if (closed.compareAndSet(false, true)) {
                if (streamOpened) runCatching { stream.close() }
                activeBodyFiles.remove(file)
                file.delete()
            }
        }
    }

    internal fun toResponse(req: Request, json: String): Response {
        val o = Json.parseToJsonElement(json).jsonObject
        o["error"]?.let { throw IOException(it.jsonPrimitive.content) }
        val headers = parseHeaders(o["headers"]!!.toString())
        val bytes = Base64.getDecoder().decode(o["body"]!!.jsonPrimitive.content)
        return Response.Builder()
            .request(req)
            .protocol(Protocol.HTTP_1_1)
            .code(o["status"]!!.jsonPrimitive.content.toInt())
            .message("")
            .headers(headers)
            .body(bytes.toResponseBody(headers["Content-Type"]?.toMediaTypeOrNull()))
            .build()
    }
}
