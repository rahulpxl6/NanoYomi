@file:JvmName("RequestsKt")

package eu.kanade.tachiyomi.network

import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.get
import android.content.Context
import kotlinx.coroutines.asCoroutineDispatcher
import okhttp3.CacheControl
import okhttp3.Headers
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.Cache
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.RequestBody.Companion.toRequestBody
import java.io.File
import java.util.concurrent.TimeUnit

private val DEFAULT_CACHE_CONTROL = CacheControl.Builder().maxAge(10, TimeUnit.MINUTES).build()
private val DEFAULT_HEADERS = Headers.Builder().build()
private val DEFAULT_BODY: RequestBody = okhttp3.FormBody.Builder().build()

fun GET(url: String, headers: Headers = DEFAULT_HEADERS, cache: CacheControl = DEFAULT_CACHE_CONTROL): Request =
    GET(url.toHttpUrl(), headers, cache)

fun GET(url: HttpUrl, headers: Headers = DEFAULT_HEADERS, cache: CacheControl = DEFAULT_CACHE_CONTROL): Request =
    Request.Builder().url(url).headers(headers).cacheControl(cache).build()

fun POST(
    url: String,
    headers: Headers = DEFAULT_HEADERS,
    body: RequestBody = DEFAULT_BODY,
    cache: CacheControl = DEFAULT_CACHE_CONTROL,
): Request = Request.Builder().url(url).post(body).headers(headers).cacheControl(cache).build()

class HttpException(val code: Int) : IllegalStateException("HTTP error $code")

class NetworkHelper(context: Context) {
    /** Every extension builds its client from this one, so a solved challenge works for all of them. */
    val cookieJar = HostCookieJar(File(context.filesDir, "cookies.txt"))

    /** cf_clearance only works with the user agent that earned it. */
    val userAgents = UserAgentOverrides(File(context.filesDir, "useragents.txt"))

    val doh = DynamicDohDns()
    val dataSaver = DataSaverInterceptor()
    val mangaDexAuth = MangaDexAuthInterceptor()
    private val httpCache = Cache(File(context.cacheDir, "network"), 5L * 1024 * 1024)

    // keiyoushi's shared code looks for these three interceptors by name; CompressionInterceptor handles br/zstd/gzip.
    val client: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(30, TimeUnit.SECONDS)
        .readTimeout(30, TimeUnit.SECONDS)
        .callTimeout(2, TimeUnit.MINUTES)
        .dns(doh)
        .cache(httpCache)
        .addInterceptor(UncaughtExceptionInterceptor())
        .addInterceptor(UserAgentInterceptor())
        .addInterceptor(RangeSafeCompressionInterceptor(okhttp3.brotli.Brotli, okhttp3.zstd.Zstd, okhttp3.Gzip))
        .addInterceptor(dataSaver)
        .addInterceptor(CloudflareInterceptor())
        .addNetworkInterceptor(RateLimitInterceptor())
        .addNetworkInterceptor(userAgents) // last, so it wins over whatever the extension set
        .addNetworkInterceptor(mangaDexAuth)
        .cookieJar(cookieJar)
        .build()

    /** Matches Mihon's NetworkHelper API for extensions referencing network.cloudflareClient. */
    val cloudflareClient: OkHttpClient get() = client

    /** Matches Mihon's NetworkHelper API for extensions querying the default User-Agent string. */
    fun defaultUserAgentProvider(): String = USER_AGENT

    fun clearAll() {
        cookieJar.clear()
        userAgents.clear()
        BrowserFetch.clear()
        runCatching { httpCache.evictAll() }
    }

    companion object {
        const val USER_AGENT =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36"
    }
}

/** Rethrows other exceptions as IOException so OkHttp reports them instead of crashing its thread. keiyoushi checks for it by name. */
class UncaughtExceptionInterceptor : okhttp3.Interceptor {
    override fun intercept(chain: okhttp3.Interceptor.Chain): okhttp3.Response = try {
        chain.proceed(chain.request())
    } catch (e: Exception) {
        throw if (e is java.io.IOException) e else java.io.IOException(e)
    }
}

class UserAgentInterceptor : okhttp3.Interceptor {
    override fun intercept(chain: okhttp3.Interceptor.Chain): okhttp3.Response {
        val req = chain.request()
        if (!req.header("User-Agent").isNullOrEmpty()) return chain.proceed(req)
        return chain.proceed(req.newBuilder().removeHeader("User-Agent").addHeader("User-Agent", NetworkHelper.USER_AGENT).build())
    }
}

/** Attaches the renewed MangaDex OAuth Bearer token strictly on direct HTTPS calls to api.mangadex.org:443. */
class MangaDexAuthInterceptor : okhttp3.Interceptor {
    private data class AuthState(val token: String, val expiresAtMs: Long)

    @Volatile
    private var state: AuthState = AuthState("", 0L)

    fun set(token: String, expiresAt: Long) {
        val clean = token.trim()
        state = if (clean.isEmpty()) AuthState("", 0L) else AuthState(clean, expiresAt)
    }

    override fun intercept(chain: okhttp3.Interceptor.Chain): okhttp3.Response {
        val req = chain.request()
        val snap = state
        if (snap.token.isEmpty()
            || (snap.expiresAtMs > 0L && System.currentTimeMillis() >= snap.expiresAtMs)
            || !req.url.scheme.equals("https", ignoreCase = true)
            || !req.url.host.equals("api.mangadex.org", ignoreCase = true)
            || req.url.port != 443
            || !req.header("Authorization").isNullOrEmpty()
        ) {
            return chain.proceed(req)
        }
        return chain.proceed(req.newBuilder().header("Authorization", "Bearer ${snap.token}").build())
    }
}

/** Remembers the user agent that passed a site's challenge (Byparr picks its own) and uses it for the site and its subdomains. */
class UserAgentOverrides(private val file: File) : okhttp3.Interceptor {
    private val byHost = java.util.concurrent.ConcurrentHashMap<String, String>()
    private val fileLock = Any()

    init {
        if (file.exists()) {
            runCatching {
                file.readLines().forEach { line ->
                    val (host, ua) = line.split('\t', limit = 2).takeIf { it.size == 2 } ?: return@forEach
                    val cleanHost = normalizeHost(host)
                    val cleanUa = sanitizeUserAgent(ua)
                    if (cleanHost.isNotEmpty() && cleanUa.isNotEmpty()) {
                        byHost[cleanHost] = cleanUa
                    }
                }
            }
        }
    }

    fun set(host: String, userAgent: String) {
        val cleanHost = normalizeHost(host)
        val cleanUa = sanitizeUserAgent(userAgent)
        if (cleanHost.isEmpty()) return
        synchronized(fileLock) {
            val next = LinkedHashMap(byHost)
            if (cleanUa.isEmpty()) {
                next.remove(cleanHost)
            } else {
                next[cleanHost] = cleanUa
            }
            writeAtomically(file, next.entries.joinToString("") { "${it.key}\t${it.value}\n" })
            if (cleanUa.isEmpty()) {
                byHost.remove(cleanHost)
            } else {
                byHost[cleanHost] = cleanUa
            }
        }
    }

    fun forHost(host: String): String? = lookup(host)?.first

    private fun lookup(host: String): Pair<String, Boolean>? {
        val target = normalizeHost(host)
        if (target.isEmpty()) return null
        return generateSequence(target) { h -> h.substringAfter('.', "").takeIf { it.contains('.') } }
            .firstNotNullOfOrNull { candidate -> byHost[candidate]?.let { it to (candidate == target) } }
    }

    fun clear() {
        synchronized(fileLock) {
            byHost.clear()
            runCatching { file.delete() }
        }
    }

    override fun intercept(chain: okhttp3.Interceptor.Chain): okhttp3.Response {
        val req = chain.request()
        val (ua, isExact) = lookup(req.url.host) ?: return chain.proceed(req)
        val existing = req.header("User-Agent")
        // Preserve explicit per-extension CDN/API UAs on subdomains; always match exact challenged hosts.
        if (!isExact && !existing.isNullOrBlank() && existing != NetworkHelper.USER_AGENT) {
            return chain.proceed(req)
        }
        val builder = req.newBuilder()
        var changed = false
        if (existing != ua) {
            builder.header("User-Agent", ua)
            changed = true
        }
        if (alignClientHints(builder, req, ua)) changed = true
        return chain.proceed(if (changed) builder.build() else req)
    }

    companion object {
        // Match Edg/ before Chrome/ because Edge UAs include both tokens (sometimes differing majors).
        private val EDGE_MAJOR_RE = Regex("""(?:Edg|EdgA|EdgiOS)/(\d+)\.""")
        private val CHROME_MAJOR_RE = Regex("""(?:Chrome|Chromium)/(\d+)\.""")
        private val HIGH_ENTROPY_HINTS = listOf(
            "Sec-CH-UA-Full-Version-List",
            "Sec-CH-UA-Full-Version",
            "Sec-CH-UA-Platform-Version",
            "Sec-CH-UA-Arch",
            "Sec-CH-UA-Bitness",
            "Sec-CH-UA-Model",
        )

        internal fun alignClientHints(builder: okhttp3.Request.Builder, req: okhttp3.Request, ua: String): Boolean {
            val hasAnyHint = req.header("Sec-CH-UA") != null ||
                req.header("Sec-CH-UA-Platform") != null ||
                req.header("Sec-CH-UA-Mobile") != null ||
                HIGH_ENTROPY_HINTS.any { req.header(it) != null }
            if (!hasAnyHint) return false
            // Match Edg/EdgA/EdgiOS before Chrome/ because Edge UAs include both tokens (sometimes differing majors).
            val edgeMajor = EDGE_MAJOR_RE.find(ua)?.groupValues?.get(1)
            val major = edgeMajor ?: CHROME_MAJOR_RE.find(ua)?.groupValues?.get(1)
            var changed = false
            if (major == null) {
                // Non-Chromium UA (e.g. Firefox/Safari): never send conflicting Chromium Sec-CH-UA hints.
                if (req.header("Sec-CH-UA") != null) { builder.removeHeader("Sec-CH-UA"); changed = true }
                if (req.header("Sec-CH-UA-Platform") != null) { builder.removeHeader("Sec-CH-UA-Platform"); changed = true }
                if (req.header("Sec-CH-UA-Mobile") != null) { builder.removeHeader("Sec-CH-UA-Mobile"); changed = true }
                HIGH_ENTROPY_HINTS.forEach { h ->
                    if (req.header(h) != null) { builder.removeHeader(h); changed = true }
                }
                return changed
            }
            val brand = if (edgeMajor != null) "Microsoft Edge" else "Google Chrome"
            val chUa = "\"Chromium\";v=\"$major\", \"$brand\";v=\"$major\", \"Not.A/Brand\";v=\"99\""
            var identityChanged = req.header("Sec-CH-UA") == null && HIGH_ENTROPY_HINTS.any { req.header(it) != null }
            if (req.header("Sec-CH-UA") != null && req.header("Sec-CH-UA") != chUa) {
                builder.header("Sec-CH-UA", chUa)
                changed = true
                identityChanged = true
            }
            val platform = when {
                ua.contains("Windows", ignoreCase = true) -> "\"Windows\""
                ua.contains("iPhone", ignoreCase = true) || ua.contains("iPad", ignoreCase = true) || ua.contains("iPod", ignoreCase = true) -> "\"iOS\""
                ua.contains("Macintosh", ignoreCase = true) || ua.contains("Mac OS X", ignoreCase = true) -> "\"macOS\""
                ua.contains("Android", ignoreCase = true) -> "\"Android\""
                ua.contains("Linux", ignoreCase = true) -> "\"Linux\""
                else -> null
            }
            if (platform != null && req.header("Sec-CH-UA-Platform") != null && req.header("Sec-CH-UA-Platform") != platform) {
                builder.header("Sec-CH-UA-Platform", platform)
                changed = true
                identityChanged = true
            }
            val mobile = if (ua.contains("Mobile", ignoreCase = true) || ua.contains("Android", ignoreCase = true)) "?1" else "?0"
            if (req.header("Sec-CH-UA-Mobile") != null && req.header("Sec-CH-UA-Mobile") != mobile) {
                builder.header("Sec-CH-UA-Mobile", mobile)
                changed = true
                identityChanged = true
            }
            if (identityChanged) {
                // Drop stale high-entropy hints that no longer match the rewritten UA major/platform.
                HIGH_ENTROPY_HINTS.forEach { h ->
                    if (req.header(h) != null) { builder.removeHeader(h); changed = true }
                }
            }
            return changed
        }

        internal fun normalizeHost(host: String): String =
            host.trim().trimEnd('.').lowercase(java.util.Locale.ROOT)

        internal fun sanitizeUserAgent(ua: String): String =
            ua.filter { it in ' '..'~' }.trim()
    }
}

/** A Cloudflare challenge the app has to solve in a webview with exactly [userAgent], then send back the cookies. */
class CloudflareChallengeException(val url: String, val userAgent: String) :
    java.io.IOException("Cloudflare challenge at $url")

/** OkHttp can't pass for a browser whose user agent extensions don't recognise, so the browser makes the site's requests. */
private fun passedWithUnknownBrowser(host: String): Boolean {
    val ua = Injekt.get<NetworkHelper>().userAgents.forHost(host) ?: return false
    return !Regex("Chrome/|Chromium/|Firefox/|\\((iPhone|iPad|iPod|Macintosh);").containsMatchIn(ua)
}

/** Reports a Cloudflare or DDoS-Guard challenge page instead of handing its HTML to the extension. */
class CloudflareInterceptor : okhttp3.Interceptor {
    override fun intercept(chain: okhttp3.Interceptor.Chain): okhttp3.Response {
        val req = chain.request()
        if (BrowserFetch.handles(req.url.host) || passedWithUnknownBrowser(req.url.host)) return BrowserFetch.fetch(req)
        val res = chain.proceed(req)
        if (isChallengeResponse(res)) {
            res.close()
            val ua = Injekt.get<NetworkHelper>().userAgents.forHost(req.url.host) ?: req.header("User-Agent") ?: NetworkHelper.USER_AGENT
            throw CloudflareChallengeException(req.url.toString(), ua)
        }
        return res
    }

    companion object {
        private val CHALLENGE_CODES = setOf(403, 429, 503, 520, 521, 522, 523, 524, 525, 526)
        private val CF_BODY_RE = Regex(
            """_cf_chl_opt|cf-challenge|/cdn-cgi/challenge-platform|challenge-form|challenge-running|cf-turnstile|just a moment|checking your browser|attention required!\s*\|\s*cloudflare|enable javascript and cookies to continue""",
            RegexOption.IGNORE_CASE,
        )
        private val DDOS_GUARD_BODY_RE = Regex(
            """check\.ddos-guard\.net|__ddg|checking your browser|ddos protection by ddos-guard""",
            RegexOption.IGNORE_CASE,
        )
        private val STRICT_CHALLENGE_RE = Regex(
            """_cf_chl_opt|/cdn-cgi/challenge-platform|cf-turnstile""",
            RegexOption.IGNORE_CASE,
        )

        internal fun isChallengeResponse(res: okhttp3.Response): Boolean {
            if (res.code !in CHALLENGE_CODES) return false
            if (res.header("cf-mitigated")?.equals("challenge", ignoreCase = true) == true) return true
            val contentType = res.header("Content-Type").orEmpty().lowercase(java.util.Locale.ROOT)
            if (!contentType.startsWith("text/html")) return false
            val server = res.header("Server").orEmpty().lowercase(java.util.Locale.ROOT)
            val body = runCatching { res.peekBody(64L * 1024L).string() }.getOrDefault("")
            if (body.isEmpty()) return false
            return when {
                server.startsWith("cloudflare") -> CF_BODY_RE.containsMatchIn(body)
                server.startsWith("ddos-guard") -> DDOS_GUARD_BODY_RE.containsMatchIn(body)
                else -> STRICT_CHALLENGE_RE.containsMatchIn(body)
            }
        }
    }
}

private fun writeAtomically(file: File, content: String) {
    val parent = file.parentFile ?: File(".")
    parent.mkdirs()
    val tmp = java.nio.file.Files.createTempFile(parent.toPath(), file.name, ".tmp").toFile()
    try {
        tmp.writeText(content, Charsets.UTF_8)
        try {
            java.nio.file.Files.move(
                tmp.toPath(),
                file.toPath(),
                java.nio.file.StandardCopyOption.REPLACE_EXISTING,
                java.nio.file.StandardCopyOption.ATOMIC_MOVE,
            )
        } catch (_: java.nio.file.AtomicMoveNotSupportedException) {
            java.nio.file.Files.move(
                tmp.toPath(),
                file.toPath(),
                java.nio.file.StandardCopyOption.REPLACE_EXISTING,
            )
        }
    } catch (e: Exception) {
        tmp.delete()
        throw e
    }
}

/** Cookies saved to [file] through a unique temp file with debounced flushing, so a crash can't truncate it. */
class HostCookieJar(private val file: File, private val flushDelayMs: Long = 500L) : okhttp3.CookieJar {
    private val cookies = LinkedHashMap<String, okhttp3.Cookie>()
    private val lock = Any()
    private val ipcQueue = ArrayDeque<Triple<Long, String, List<okhttp3.Cookie>>>()
    private var ipcGen = 0L
    private var ipcRunning = false
    private var dirty = false
    private var pendingFlush: java.util.concurrent.ScheduledFuture<*>? = null
    private val scheduler = java.util.concurrent.Executors.newSingleThreadScheduledExecutor { r ->
        Thread(r, "cookie-jar-flush").apply { isDaemon = true }
    }

    init {
        if (file.exists()) {
            runCatching {
                file.readLines().forEach { line ->
                    val (url, raw) = line.split('\t', limit = 2).takeIf { it.size == 2 } ?: return@forEach
                    val u = url.toHttpUrlOrNull() ?: return@forEach
                    okhttp3.Cookie.parse(u, raw)?.let { cookies[key(it)] = it }
                }
            }
        }
    }

    private fun key(c: okhttp3.Cookie) = "${c.name}|${c.domain}|${c.path}|${c.hostOnly}"

    private fun scheduleFlushLocked() {
        dirty = true
        if (flushDelayMs <= 0L) {
            runCatching { persistLocked() }.onFailure { System.err.println("cookie-jar: flush failed: $it") }
            return
        }
        if (pendingFlush?.isDone != false) {
            pendingFlush = scheduler.schedule({ flush() }, flushDelayMs, TimeUnit.MILLISECONDS)
        }
    }

    override fun saveFromResponse(url: HttpUrl, cookies: List<okhttp3.Cookie>) {
        if (cookies.isEmpty()) return
        val shouldDrain = synchronized(lock) {
            cookies.forEach { this.cookies[key(it)] = it }
            scheduleFlushLocked()
            ipcQueue.addLast(Triple(ipcGen, url.toString(), cookies))
            if (!ipcRunning) {
                ipcRunning = true
                true
            } else {
                false
            }
        }
        if (shouldDrain) drainIpc()
    }

    private fun drainIpc() {
        while (true) {
            val next = synchronized(lock) {
                if (ipcQueue.isEmpty()) {
                    ipcRunning = false
                    return
                }
                val item = ipcQueue.removeFirst()
                if (item.first != ipcGen) continue else item.second to item.third.map { it.toString() }
            }
            yomi.host.WebViews.cookiesStored(next.first, next.second)
        }
    }

    override fun loadForRequest(url: HttpUrl): List<okhttp3.Cookie> = synchronized(lock) {
        val now = System.currentTimeMillis()
        if (cookies.values.removeIf { it.expiresAt < now }) {
            scheduleFlushLocked()
        }
        cookies.values.filter { it.matches(url) }
    }

    /** Takes Set-Cookie values from the app's webview; skips malformed entries instead of dropping the batch. */
    fun add(url: HttpUrl, setCookies: List<String>) {
        val parsed = setCookies.mapNotNull { raw ->
            okhttp3.Cookie.parse(url, raw).also {
                if (it == null) System.err.println("cookie-jar: skipped invalid cookie for ${url.host}")
            }
        }
        if (parsed.isNotEmpty()) saveFromResponse(url, parsed)
    }

    fun hasCookies(): Boolean = synchronized(lock) {
        val now = System.currentTimeMillis()
        if (cookies.values.removeIf { it.expiresAt < now }) {
            scheduleFlushLocked()
        }
        cookies.isNotEmpty()
    }

    fun clear() {
        removeAll()
    }

    fun removeAll(): Boolean = synchronized(lock) {
        val had = cookies.isNotEmpty() || file.exists()
        pendingFlush?.cancel(false)
        pendingFlush = null
        dirty = false
        cookies.clear()
        ipcGen += 1
        ipcQueue.clear()
        runCatching { file.delete() }
        had
    }

    fun removeSessionCookies(): Boolean = synchronized(lock) {
        val removed = cookies.values.removeIf { !it.persistent }
        if (removed) {
            val kept = ipcQueue.mapNotNull { (gen, url, list) ->
                val persistent = list.filter { it.persistent }
                if (persistent.isEmpty()) null else Triple(gen, url, persistent)
            }
            ipcQueue.clear()
            ipcQueue.addAll(kept)
            scheduleFlushLocked()
        }
        removed
    }

    fun flush() {
        synchronized(lock) {
            pendingFlush?.cancel(false)
            pendingFlush = null
            if (dirty) {
                runCatching { persistLocked() }.onFailure { System.err.println("cookie-jar: flush failed: $it") }
            }
        }
    }

    private fun persistLocked() {
        val now = System.currentTimeMillis()
        val text = cookies.values
            .filter { it.expiresAt > now }
            .joinToString("") { c ->
                val host = if (':' in c.domain && !c.domain.startsWith("[")) "[${c.domain}]" else c.domain
                "${if (c.secure) "https" else "http"}://$host${c.path}\t$c\n"
            }
        writeAtomically(file, text)
        dirty = false
    }
}

class DynamicDohDns internal constructor(
    private val resolverClient: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(5, TimeUnit.SECONDS)
        .readTimeout(5, TimeUnit.SECONDS)
        .build(),
    private val systemDns: okhttp3.Dns = okhttp3.Dns.SYSTEM,
    private val nowMs: () -> Long = System::currentTimeMillis,
) : okhttp3.Dns {
    constructor() : this(
        OkHttpClient.Builder()
            .connectTimeout(5, TimeUnit.SECONDS)
            .readTimeout(5, TimeUnit.SECONDS)
            .build(),
        okhttp3.Dns.SYSTEM,
        System::currentTimeMillis,
    )

    private data class CacheEntry(val addrs: List<java.net.InetAddress>, val expiresAtMs: Long)

    @Volatile
    private var endpointUrl: String? = null
    private val endpointVersion = java.util.concurrent.atomic.AtomicInteger(0)

    var endpoint: String?
        get() = endpointUrl
        set(value) {
            val clean = value?.trim()?.ifEmpty { null }
            if (clean != endpointUrl) {
                endpointUrl = clean
                endpointVersion.incrementAndGet()
                cache.clear()
            }
        }

    private val cache = java.util.concurrent.ConcurrentHashMap<String, CacheEntry>()

    private sealed class QueryOutcome {
        data class Found(val addrs: List<java.net.InetAddress>, val ttlSecs: Int) : QueryOutcome()
        data object NoRecords : QueryOutcome()
        data object Error : QueryOutcome()
    }

    override fun lookup(hostname: String): List<java.net.InetAddress> {
        val rawUrl = endpointUrl ?: return systemDns.lookup(hostname)
        val parsed = rawUrl.toHttpUrlOrNull()?.takeIf { it.scheme == "https" } ?: return systemDns.lookup(hostname)
        if (shouldBypassDoh(hostname)) return systemDns.lookup(hostname)
        val version = endpointVersion.get()
        val normalizedUrl = normalizeEndpoint(parsed.toString())
        val lowerHost = hostname.trim().trimEnd('.').lowercase(java.util.Locale.ROOT)
        val cacheKey = "$normalizedUrl|$lowerHost"
        val now = nowMs()
        cache[cacheKey]?.let { entry ->
            if (entry.expiresAtMs > now) return entry.addrs
            cache.remove(cacheKey, entry)
        }
        val isJsonOnly = isJsonResolveEndpoint(normalizedUrl)
        val o4 = runCatching { queryType(normalizedUrl, lowerHost, 1, isJsonOnly) }.getOrDefault(QueryOutcome.Error)
        val o6 = runCatching { queryType(normalizedUrl, lowerHost, 28, isJsonOnly) }.getOrDefault(QueryOutcome.Error)
        val v4 = (o4 as? QueryOutcome.Found)?.addrs.orEmpty()
        val v6 = (o6 as? QueryOutcome.Found)?.addrs.orEmpty()
        val merged = (v4 + v6).distinct()
        if (merged.isNotEmpty()) {
            val ttl4 = (o4 as? QueryOutcome.Found)?.ttlSecs ?: DNS_TTL_MAX_S
            val ttl6 = (o6 as? QueryOutcome.Found)?.ttlSecs ?: DNS_TTL_MAX_S
            val ttl = minOf(ttl4, ttl6).coerceIn(DNS_TTL_MIN_S, DNS_TTL_MAX_S)
            if (endpointVersion.get() == version) storeCached(cacheKey, merged, ttl, now)
            return merged
        }
        // Negative-cache authoritative empty/NXDOMAIN answers so we never leak them to plaintext system DNS.
        if (o4 is QueryOutcome.NoRecords || o6 is QueryOutcome.NoRecords) {
            if (o4 !is QueryOutcome.Error && o6 !is QueryOutcome.Error && endpointVersion.get() == version) {
                storeCached(cacheKey, emptyList(), DNS_TTL_MIN_S, now)
                return emptyList()
            }
            if (o4 is QueryOutcome.NoRecords && o6 is QueryOutcome.NoRecords) {
                return emptyList()
            }
        }
        return systemDns.lookup(hostname)
    }

    private fun readBodyCapped(body: okhttp3.ResponseBody, maxBytes: Int): ByteArray? {
        val src = body.source()
        val out = java.io.ByteArrayOutputStream()
        val buf = ByteArray(4096)
        while (true) {
            val n = src.read(buf, 0, buf.size)
            if (n < 0) break
            if (out.size() + n > maxBytes) return null
            out.write(buf, 0, n)
        }
        return out.toByteArray()
    }

    private fun queryType(url: String, host: String, qtype: Int, jsonOnly: Boolean): QueryOutcome {
        if (!jsonOnly) {
            val wire = encodeDnsQuery(host, qtype) ?: return QueryOutcome.Error
            val req = Request.Builder()
                .url(url)
                .header("Content-Type", "application/dns-message")
                .header("Accept", "application/dns-message")
                .post(wire.toRequestBody(DNS_MEDIA_TYPE))
                .build()
            resolverClient.newCall(req).execute().use { res ->
                if (res.isSuccessful) {
                    val body = readBodyCapped(res.body, MAX_DNS_RESPONSE_BYTES) ?: return QueryOutcome.Error
                    return parseDnsOutcome(body, qtype)
                }
                if (res.code !in setOf(400, 404, 405, 415)) return QueryOutcome.Error
            }
        }
        val typeName = if (qtype == 28) "AAAA" else "A"
        val baseUrl = url.substringBefore('#')
        val sep = if ('?' in baseUrl) '&' else '?'
        val req = Request.Builder()
            .url("$baseUrl${sep}name=${java.net.URLEncoder.encode(host, "UTF-8")}&type=$typeName")
            .header("Accept", "application/dns-json")
            .build()
        return resolverClient.newCall(req).execute().use { res ->
            if (!res.isSuccessful) return@use QueryOutcome.Error
            val raw = readBodyCapped(res.body, MAX_DNS_RESPONSE_BYTES) ?: return@use QueryOutcome.Error
            parseJsonDnsOutcome(String(raw, Charsets.UTF_8), qtype)
        }
    }

    private fun storeCached(key: String, addrs: List<java.net.InetAddress>, ttlSecs: Int, now: Long) {
        synchronized(cache) {
            if (cache.size >= DNS_CACHE_MAX) {
                cache.entries.removeIf { it.value.expiresAtMs <= now }
                if (cache.size >= DNS_CACHE_MAX) {
                    cache.keys.firstOrNull()?.let { cache.remove(it) }
                }
            }
            cache[key] = CacheEntry(addrs, now + ttlSecs * 1_000L)
        }
    }

    companion object {
        private const val DNS_CACHE_MAX = 256
        private const val DNS_TTL_MIN_S = 30
        private const val DNS_TTL_MAX_S = 3600
        private const val MAX_DNS_RESPONSE_BYTES = 64 * 1024
        private val DNS_MEDIA_TYPE = "application/dns-message".toMediaType()
        private val IPV4_RE = Regex("""^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$""")
        private val IPV4_SHORT_RE = Regex("""^\d+(\.\d+){1,2}$""")

        internal fun isJsonResolveEndpoint(url: String): Boolean {
            val path = url.substringBefore('#').substringBefore('?').trimEnd('/')
            return path.endsWith("/resolve", ignoreCase = true)
        }

        internal fun normalizeEndpoint(url: String): String {
            val clean = url.substringBefore('#')
            val path = clean.substringBefore('?').trimEnd('/')
            return if (path.equals("https://dns.google/resolve", ignoreCase = true)) {
                "https://dns.google/dns-query"
            } else {
                clean
            }
        }

        internal fun isIpLiteral(raw: String): Boolean {
            val h = raw.trim().removePrefix("[").removeSuffix("]")
            if (h.isEmpty()) return false
            if (IPV4_RE.matches(h)) {
                return h.split('.').all { it.toIntOrNull() in 0..255 }
            }
            if (IPV4_SHORT_RE.matches(h)) {
                return h.split('.').all { it.toLongOrNull() != null }
            }
            if (':' in h) {
                val base = h.substringBefore('%')
                return base.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' || it == ':' || it == '.' }
            }
            return false
        }

        internal fun shouldBypassDoh(hostname: String): Boolean {
            val h = hostname.trim().trimEnd('.').lowercase(java.util.Locale.ROOT)
            if (h.isEmpty()) return true
            if (isIpLiteral(h)) return true
            if (h == "localhost" || h.endsWith(".localhost") || h.endsWith(".local") ||
                h.endsWith(".internal") || h.endsWith(".home.arpa") || h.endsWith(".lan") || h.endsWith(".arpa")
            ) {
                return true
            }
            if ('.' !in h) return true
            return false
        }

        internal fun encodeDnsQuery(host: String, qtype: Int): ByteArray? {
            val trimmed = host.trim().trimEnd('.')
            if (trimmed.isEmpty()) return null
            val ascii = runCatching { java.net.IDN.toASCII(trimmed) }.getOrNull()?.trimEnd('.') ?: return null
            if (ascii.isEmpty() || ascii.length > 253) return null
            val labels = ascii.split('.')
            if (labels.any { it.isEmpty() || it.length > 63 }) return null
            val out = java.io.ByteArrayOutputStream(12 + ascii.length + 6)
            out.write(byteArrayOf(0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0))
            for (label in labels) {
                val bytes = label.toByteArray(Charsets.US_ASCII)
                if (bytes.isEmpty() || bytes.size > 63) return null
                out.write(bytes.size)
                out.write(bytes)
            }
            out.write(0)
            out.write((qtype ushr 8) and 0xff)
            out.write(qtype and 0xff)
            out.write(0)
            out.write(1) // IN
            return out.toByteArray()
        }

        private fun skipDnsName(msg: ByteArray, start: Int): Int? {
            var offset = start
            var steps = 0
            while (offset < msg.size && steps < 128) {
                val len = msg[offset].toInt() and 0xff
                if (len == 0) return offset + 1
                if ((len and 0xc0) == 0xc0) return if (offset + 1 < msg.size) offset + 2 else null
                if ((len and 0xc0) != 0) return null
                offset += 1 + len
                steps++
            }
            return null
        }

        private fun parseDnsOutcome(msg: ByteArray, expectedQtype: Int): QueryOutcome {
            if (msg.size < 12) return QueryOutcome.Error
            val flags = ((msg[2].toInt() and 0xff) shl 8) or (msg[3].toInt() and 0xff)
            if ((flags and 0x8000) == 0 || (flags and 0x0200) != 0) return QueryOutcome.Error
            val rcode = flags and 0x0f
            if (rcode == 3) return QueryOutcome.NoRecords // NXDOMAIN
            if (rcode != 0) return QueryOutcome.Error
            val qdcount = ((msg[4].toInt() and 0xff) shl 8) or (msg[5].toInt() and 0xff)
            val ancount = ((msg[6].toInt() and 0xff) shl 8) or (msg[7].toInt() and 0xff)
            var offset = 12
            repeat(qdcount) {
                offset = skipDnsName(msg, offset) ?: return QueryOutcome.Error
                offset += 4
                if (offset > msg.size) return QueryOutcome.Error
            }
            val addrs = mutableListOf<java.net.InetAddress>()
            var minTtl = DNS_TTL_MAX_S
            repeat(ancount) {
                offset = skipDnsName(msg, offset) ?: return QueryOutcome.Error
                if (offset + 10 > msg.size) return QueryOutcome.Error
                val rtype = ((msg[offset].toInt() and 0xff) shl 8) or (msg[offset + 1].toInt() and 0xff)
                val rclass = ((msg[offset + 2].toInt() and 0xff) shl 8) or (msg[offset + 3].toInt() and 0xff)
                val ttlLong = ((msg[offset + 4].toLong() and 0xff) shl 24) or
                    ((msg[offset + 5].toLong() and 0xff) shl 16) or
                    ((msg[offset + 6].toLong() and 0xff) shl 8) or
                    (msg[offset + 7].toLong() and 0xff)
                val rdlen = ((msg[offset + 8].toInt() and 0xff) shl 8) or (msg[offset + 9].toInt() and 0xff)
                offset += 10
                if (offset + rdlen > msg.size) return QueryOutcome.Error
                if (rclass == 1 && rtype == expectedQtype && ((rtype == 1 && rdlen == 4) || (rtype == 28 && rdlen == 16))) {
                    val slice = msg.copyOfRange(offset, offset + rdlen)
                    addrs.add(java.net.InetAddress.getByAddress(slice))
                    val ttlClamped = ttlLong.coerceIn(DNS_TTL_MIN_S.toLong(), DNS_TTL_MAX_S.toLong()).toInt()
                    minTtl = minOf(minTtl, ttlClamped)
                }
                offset += rdlen
            }
            return if (addrs.isEmpty()) QueryOutcome.NoRecords else QueryOutcome.Found(addrs, minTtl)
        }

        private fun parseJsonDnsOutcome(raw: String, expectedQtype: Int): QueryOutcome {
            val root = runCatching {
                kotlinx.serialization.json.Json.parseToJsonElement(raw) as? kotlinx.serialization.json.JsonObject
            }.getOrNull() ?: return QueryOutcome.Error
            val statusPrim = (root["Status"] as? kotlinx.serialization.json.JsonPrimitive)
                ?.takeIf { it !is kotlinx.serialization.json.JsonNull && !it.isString }
                ?: return QueryOutcome.Error
            val status = statusPrim.content.toIntOrNull() ?: return QueryOutcome.Error
            if (status == 3) return QueryOutcome.NoRecords
            if (status != 0) return QueryOutcome.Error
            val answers = root["Answer"] as? kotlinx.serialization.json.JsonArray ?: return QueryOutcome.NoRecords
            val expectedBytes = if (expectedQtype == 28) 16 else 4
            val addrs = mutableListOf<java.net.InetAddress>()
            var minTtl = DNS_TTL_MAX_S
            for (el in answers) {
                val obj = el as? kotlinx.serialization.json.JsonObject ?: continue
                val typePrim = (obj["type"] as? kotlinx.serialization.json.JsonPrimitive)
                    ?.takeIf { it !is kotlinx.serialization.json.JsonNull && !it.isString }
                    ?: continue
                val typeNum = typePrim.content.toIntOrNull() ?: continue
                if (typeNum != expectedQtype) continue
                val data = (obj["data"] as? kotlinx.serialization.json.JsonPrimitive)
                    ?.takeIf { it !is kotlinx.serialization.json.JsonNull && it.isString }
                    ?.content?.trim() ?: continue
                val addr = parseStrictIpLiteral(data, expectedQtype) ?: continue
                if (addr.address.size != expectedBytes) continue
                addrs.add(addr)
                val ttl = (obj["TTL"] as? kotlinx.serialization.json.JsonPrimitive)
                    ?.takeIf { it !is kotlinx.serialization.json.JsonNull && !it.isString }
                    ?.content?.toLongOrNull()
                if (ttl != null) {
                    minTtl = minOf(minTtl, ttl.coerceIn(DNS_TTL_MIN_S.toLong(), DNS_TTL_MAX_S.toLong()).toInt())
                }
            }
            return if (addrs.isEmpty()) QueryOutcome.NoRecords else QueryOutcome.Found(addrs, minTtl)
        }

        internal fun canonicalIpv6Literal(raw: String): String? {
            val bytes = parseIpv6Bytes(raw.trim()) ?: return null
            val groups = IntArray(8) { i ->
                ((bytes[i * 2].toInt() and 0xff) shl 8) or (bytes[i * 2 + 1].toInt() and 0xff)
            }
            var bestStart = -1
            var bestLen = 0
            var curStart = -1
            var curLen = 0
            for (i in 0 until 8) {
                if (groups[i] == 0) {
                    if (curStart < 0) curStart = i
                    curLen++
                    if (curLen > bestLen) {
                        bestStart = curStart
                        bestLen = curLen
                    }
                } else {
                    curStart = -1
                    curLen = 0
                }
            }
            if (bestLen < 2) {
                return groups.joinToString(":") { it.toString(16) }
            }
            val left = (0 until bestStart).joinToString(":") { groups[it].toString(16) }
            val right = ((bestStart + bestLen) until 8).joinToString(":") { groups[it].toString(16) }
            return "$left::$right"
        }

        private fun parseIpv6Bytes(raw: String): ByteArray? {
            if (raw.isEmpty() || ':' !in raw || raw.contains(":::")) return null
            val halves = raw.split("::", limit = 3)
            if (halves.size > 2) return null
            fun parseSide(side: String, allowV4Tail: Boolean): List<Int>? {
                if (side.isEmpty()) return emptyList()
                val parts = side.split(':')
                val out = ArrayList<Int>()
                for ((idx, part) in parts.withIndex()) {
                    if ('.' in part) {
                        if (!allowV4Tail || idx != parts.lastIndex) return null
                        if (!IPV4_RE.matches(part)) return null
                        val octs = part.split('.').map { it.toIntOrNull() ?: return null }
                        if (octs.any { it !in 0..255 }) return null
                        out += (octs[0] shl 8) or octs[1]
                        out += (octs[2] shl 8) or octs[3]
                    } else {
                        if (part.isEmpty() || part.length > 4) return null
                        val v = part.toIntOrNull(16) ?: return null
                        if (v !in 0..0xffff) return null
                        out += v
                    }
                }
                return out
            }
            val left = parseSide(halves[0], allowV4Tail = halves.size == 1) ?: return null
            val groups = if (halves.size == 2) {
                val right = parseSide(halves[1], allowV4Tail = true) ?: return null
                val zeros = 8 - left.size - right.size
                if (zeros < 1) return null
                left + List(zeros) { 0 } + right
            } else {
                if (left.size != 8) return null
                left
            }
            val bytes = ByteArray(16)
            for (i in 0 until 8) {
                bytes[i * 2] = (groups[i] ushr 8).toByte()
                bytes[i * 2 + 1] = groups[i].toByte()
            }
            return bytes
        }

        private fun parseStrictIpLiteral(raw: String, qtype: Int): java.net.InetAddress? =
            if (qtype == 1) {
                if (!IPV4_RE.matches(raw)) null
                else {
                    val octs = raw.split('.').map { it.toIntOrNull() ?: return null }
                    if (octs.any { it !in 0..255 }) null
                    else java.net.InetAddress.getByAddress(ByteArray(4) { octs[it].toByte() })
                }
            } else {
                val bytes = parseIpv6Bytes(raw) ?: return null
                java.net.InetAddress.getByAddress(bytes)
            }

        internal fun isLoopbackHost(host: String): Boolean {
            val h = host.trim().trimStart('[').trimEnd(']').trimEnd('.').lowercase(java.util.Locale.ROOT)
            if (h == "localhost" || h == "::1") return true
            parseIpv6Bytes(h)?.let { b ->
                return (0 until 15).all { b[it] == 0.toByte() } && b[15] == 1.toByte()
            }
            return IPV4_RE.matches(h) && h.startsWith("127.") && h.split('.').all { it.toIntOrNull() in 0..255 }
        }

        internal fun parseDnsResponse(msg: ByteArray): Pair<List<java.net.InetAddress>, Int>? {
            val v4 = parseDnsOutcome(msg, 1)
            if (v4 is QueryOutcome.Found) return v4.addrs to v4.ttlSecs
            val v6 = parseDnsOutcome(msg, 28)
            return if (v6 is QueryOutcome.Found) v6.addrs to v6.ttlSecs else null
        }
    }
}

class DataSaverInterceptor : okhttp3.Interceptor {
    @Volatile
    var enabled: Boolean = false
    @Volatile
    var quality: Int = 65
    @Volatile
    var proxyPrefix: String = ""
    @Volatile
    var allowHttpProxy: Boolean = false

    private fun isLoopback(host: String): Boolean = DynamicDohDns.isLoopbackHost(host)

    internal fun buildProxyRequest(req: Request): Request? {
        if (!enabled || req.method != "GET") return null
        if (isLoopback(req.url.host)) return null
        val accept = req.header("Accept").orEmpty().lowercase(java.util.Locale.ROOT)
        val path = req.url.encodedPath.lowercase(java.util.Locale.ROOT)
        val looksImage = accept.contains("image/") ||
            path.endsWith(".jpg") || path.endsWith(".jpeg") || path.endsWith(".png") ||
            path.endsWith(".webp") || path.endsWith(".avif") || path.endsWith(".jxl") ||
            path.endsWith(".gif") || path.endsWith(".bmp")
        if (!looksImage) return null
        val prefix = proxyPrefix.trim()
        if (prefix.isEmpty()) return null
        val lowerPrefix = prefix.lowercase(java.util.Locale.ROOT)
        val schemeOk = lowerPrefix.startsWith("https://") || (allowHttpProxy && lowerPrefix.startsWith("http://"))
        if (!schemeOk) return null
        val target = req.url.toString()
        if (target.startsWith(prefix)) return null
        val encoded = java.net.URLEncoder.encode(target, "UTF-8")
        val q = quality.coerceIn(40, 90).toString()
        val rewritten = if (prefix.contains("{url}")) {
            prefix.replace("{url}", encoded).replace("{q}", q)
        } else {
            val sep = if (prefix.contains('?')) '&' else '?'
            "$prefix${sep}url=$encoded&q=$q&output=webp"
        }
        val rewrittenUrl = rewritten.toHttpUrlOrNull() ?: return null
        if (rewrittenUrl.scheme != "https" && !(allowHttpProxy && rewrittenUrl.scheme == "http")) return null
        val builder = req.newBuilder().url(rewrittenUrl)
        val sameOrigin = rewrittenUrl.scheme == req.url.scheme &&
            rewrittenUrl.host.equals(req.url.host, ignoreCase = true) &&
            rewrittenUrl.port == req.url.port
        if (!sameOrigin) {
            builder
                .removeHeader("Cookie")
                .removeHeader("Authorization")
                .removeHeader("Proxy-Authorization")
                .removeHeader("Referer")
        }
        return builder.build()
    }

    override fun intercept(chain: okhttp3.Interceptor.Chain): okhttp3.Response {
        val req = chain.request()
        val next = buildProxyRequest(req) ?: return chain.proceed(req)
        return runCatching {
            val res = chain.proceed(next)
            if (res.isSuccessful) res else {
                res.close()
                chain.proceed(req)
            }
        }.getOrElse { chain.proceed(req) }
    }
}

/** CompressionInterceptor wrapper matching BridgeInterceptor's safeguard: never request compressed bytes for Range requests. */
class RangeSafeCompressionInterceptor(
    vararg algorithms: okhttp3.CompressionInterceptor.DecompressionAlgorithm,
) : okhttp3.Interceptor {
    private val delegate = okhttp3.CompressionInterceptor(*algorithms)

    override fun intercept(chain: okhttp3.Interceptor.Chain): okhttp3.Response {
        val req = chain.request()
        if (req.header("Range") != null && req.header("Accept-Encoding") == null) {
            return chain.proceed(req)
        }
        return delegate.intercept(chain)
    }
}

/** Per-host sliding-window rate limiter protecting origins from bursts during library updates. */
class RateLimitInterceptor(
    private val maxRequests: Int = 6,
    private val windowMs: Long = 1_000L,
) : okhttp3.Interceptor {
    private class HostWindow {
        val timestamps = ArrayDeque<Long>()
    }

    private val windows = java.util.concurrent.ConcurrentHashMap<String, HostWindow>()

    override fun intercept(chain: okhttp3.Interceptor.Chain): okhttp3.Response {
        val limit = maxRequests.coerceAtLeast(1)
        val host = chain.request().url.host.lowercase(java.util.Locale.ROOT)
        if (DynamicDohDns.isLoopbackHost(host)) {
            return chain.proceed(chain.request())
        }
        val effWindowMs = windowMs.coerceAtLeast(1L)
        val windowNs = effWindowMs * 1_000_000L
        if (windows.size > 512) {
            val now = System.nanoTime()
            windows.entries.removeIf { (_, w) -> synchronized(w) { w.timestamps.isEmpty() || now - w.timestamps.last() > windowNs * 4 } }
        }
        val window = windows.computeIfAbsent(host) { HostWindow() }
        while (true) {
            if (chain.call().isCanceled()) throw java.io.IOException("Canceled")
            val sleepMs = synchronized(window) {
                val now = System.nanoTime()
                while (window.timestamps.isNotEmpty() && now - window.timestamps.first() >= windowNs) {
                    window.timestamps.removeFirst()
                }
                if (window.timestamps.size < limit) {
                    window.timestamps.addLast(now)
                    0L
                } else {
                    val waitNs = windowNs - (now - window.timestamps.first())
                    ((waitNs + 999_999L) / 1_000_000L).coerceIn(1L, effWindowMs)
                }
            }
            if (sleepMs == 0L) break
            var remaining = sleepMs
            while (remaining > 0L) {
                if (chain.call().isCanceled()) throw java.io.IOException("Canceled")
                val step = remaining.coerceAtMost(50L)
                try {
                    Thread.sleep(step)
                } catch (e: InterruptedException) {
                    Thread.currentThread().interrupt()
                    throw java.io.IOException("Interrupted while waiting for rate limit", e)
                }
                remaining -= step
            }
        }
        return chain.proceed(chain.request())
    }
}

class JavaScriptEngine(private val context: Context) {
    /** Evaluates JS via bundled quickjs-kt with memory, stack, timeout, cancellation, and cycle guards. */
    suspend fun <T> evaluate(script: String): T = evaluateWithTimeout(script, EVAL_TIMEOUT_MS)

    @Suppress("UNCHECKED_CAST")
    internal suspend fun <T> evaluateWithTimeout(script: String, timeoutMs: Long): T = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
        var pool: java.util.concurrent.ExecutorService? = null
        var dispatcher: kotlinx.coroutines.ExecutorCoroutineDispatcher? = null
        var js: com.dokar.quickjs.QuickJs? = null
        var timer: java.util.concurrent.ScheduledExecutorService? = null
        var cancelHandle: kotlinx.coroutines.DisposableHandle? = null
        var timeoutFuture: java.util.concurrent.ScheduledFuture<*>? = null
        try {
            val exec = java.util.concurrent.Executors.newSingleThreadExecutor {
                Thread(it, "js-engine").apply { isDaemon = true }
            }
            pool = exec
            val disp = exec.asCoroutineDispatcher()
            dispatcher = disp
            val engine = com.dokar.quickjs.QuickJs.create(disp)
            js = engine
            engine.memoryLimit = 32L * 1024 * 1024
            engine.maxStackSize = 512L * 1024
            engine.evaluationTimeoutMillis = timeoutMs
            val sched = java.util.concurrent.Executors.newSingleThreadScheduledExecutor {
                Thread(it, "js-watchdog").apply { isDaemon = true }
            }
            timer = sched
            cancelHandle = kotlinx.coroutines.currentCoroutineContext()[kotlinx.coroutines.Job]?.invokeOnCompletion {
                if (it != null) runCatching { engine.interruptEvaluation() }
            }
            timeoutFuture = sched.schedule({ runCatching { engine.interruptEvaluation() } }, timeoutMs, TimeUnit.MILLISECONDS)
            val raw = engine.evaluate<Any?>(script, "eval.js", false)
            val seen = java.util.Collections.newSetFromMap(java.util.IdentityHashMap<Any, Boolean>())
            stripCycles(raw, seen) as T
        } finally {
            timeoutFuture?.cancel(false)
            cancelHandle?.dispose()
            timer?.shutdownNow()
            runCatching { js?.close() }
            runCatching { dispatcher?.close() }
            pool?.shutdownNow()
        }
    }

    private fun stripCycles(value: Any?, seen: MutableSet<Any>): Any? {
        if (value == null) return null
        return when (value) {
            is List<*> -> {
                if (!seen.add(value)) return null
                try { value.map { stripCycles(it, seen) } } finally { seen.remove(value) }
            }
            is Map<*, *> -> {
                if (!seen.add(value)) return null
                try { value.entries.associate { (k, v) -> k to stripCycles(v, seen) } } finally { seen.remove(value) }
            }
            is Array<*> -> {
                if (!seen.add(value)) return null
                try { Array(value.size) { i -> stripCycles(value[i], seen) } } finally { seen.remove(value) }
            }
            else -> value
        }
    }

    companion object {
        const val EVAL_TIMEOUT_MS = 5_000L
    }
}
