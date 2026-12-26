package yomi.host

import org.w3c.dom.Element
import java.io.ByteArrayInputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import javax.xml.XMLConstants
import javax.xml.parsers.DocumentBuilderFactory

internal data class ManifestInfo(
    val pkg: String?,
    val versionName: String?,
    val label: String?,
    val entryClass: String?,
    val extLibVersion: String?,
)

/**
 * Parses both plain-text AndroidManifest.xml (with XXE disabled) and compiled binary Android XML (AXML).
 */
internal object ManifestParser {
    private const val ANDROID_NS = "http://schemas.android.com/apk/res/android"
    private const val RES_STRING_POOL_TYPE = 0x0001
    private const val RES_XML_TYPE = 0x0003
    private const val RES_XML_START_ELEMENT_TYPE = 0x0102
    private const val UTF8_FLAG = 1 shl 8
    private const val TYPE_STRING = 0x03
    private const val TYPE_FLOAT = 0x04
    private const val TYPE_INT_DEC = 0x10
    private const val TYPE_INT_HEX = 0x11
    private const val TYPE_INT_BOOLEAN = 0x12
    private const val MAX_STRINGS = 100_000
    private const val MAX_ATTRS = 1_024

    fun parse(bytes: ByteArray): ManifestInfo {
        if (bytes.size >= 8) {
            val header = ByteBuffer.wrap(bytes, 0, 8).order(ByteOrder.LITTLE_ENDIAN)
            if (header.short.toInt() and 0xFFFF == RES_XML_TYPE) {
                return parseAxml(bytes)
            }
        }
        return parseTextXml(bytes)
    }

    private fun parseTextXml(bytes: ByteArray): ManifestInfo {
        val factory = DocumentBuilderFactory.newInstance().apply {
            isNamespaceAware = true
            isExpandEntityReferences = false
            setFeature("http://apache.org/xml/features/disallow-doctype-decl", true)
            setFeature("http://xml.org/sax/features/external-general-entities", false)
            setFeature("http://xml.org/sax/features/external-parameter-entities", false)
            setFeature("http://apache.org/xml/features/nonvalidating/load-external-dtd", false)
            runCatching { setAttribute(XMLConstants.ACCESS_EXTERNAL_DTD, "") }
            runCatching { setAttribute(XMLConstants.ACCESS_EXTERNAL_SCHEMA, "") }
        }
        val doc = factory.newDocumentBuilder().parse(ByteArrayInputStream(bytes))
        val root = doc.documentElement
        var pkg: String? = null
        var versionName: String? = null
        var label: String? = null
        var entryClass: String? = null
        var extLib: String? = null

        fun androidAttr(el: Element, local: String): String? {
            if (el.hasAttributeNS(ANDROID_NS, local)) {
                return el.getAttributeNS(ANDROID_NS, local).takeIf { it.isNotEmpty() }
            }
            if (el.hasAttribute("android:$local")) {
                return el.getAttribute("android:$local").takeIf { it.isNotEmpty() }
            }
            return null
        }

        if (root.localName == "manifest" || root.tagName == "manifest") {
            pkg = root.getAttribute("package").takeIf { it.isNotBlank() }
            versionName = androidAttr(root, "versionName")
        }

        val apps = doc.getElementsByTagName("application")
        if (apps.length > 0) {
            (apps.item(0) as? Element)?.let { label = androidAttr(it, "label") }
        }

        val metas = doc.getElementsByTagName("meta-data")
        for (i in 0 until metas.length) {
            val el = metas.item(i) as? Element ?: continue
            val name = androidAttr(el, "name")?.trim() ?: continue
            val value = androidAttr(el, "value")?.trim()?.takeIf { it.isNotEmpty() } ?: continue
            when (name) {
                "tachiyomi.extension.class" -> if (entryClass == null) entryClass = value
                "tachiyomi.extension.lib.version", "mihon.extension.lib.version" -> if (extLib == null) extLib = value
            }
        }
        return ManifestInfo(pkg, versionName, label, entryClass, extLib)
    }

    private fun parseAxml(bytes: ByteArray): ManifestInfo {
        val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        if (buf.remaining() < 8) throw IllegalArgumentException("truncated AXML header")
        buf.position(4)
        val totalSize = buf.int
        if (totalSize < 8 || totalSize > bytes.size) throw IllegalArgumentException("invalid AXML size: $totalSize")

        var strings: List<String> = emptyList()
        var pkg: String? = null
        var versionName: String? = null
        var label: String? = null
        var entryClass: String? = null
        var extLib: String? = null

        fun strAt(idx: Int): String? = if (idx in strings.indices) strings[idx] else null

        var pos = 8
        while (pos + 8 <= totalSize) {
            buf.position(pos)
            val chunkType = buf.short.toInt() and 0xFFFF
            val headerSize = buf.short.toInt() and 0xFFFF
            val chunkSize = buf.int
            if (headerSize < 8 || chunkSize < headerSize || pos.toLong() + chunkSize > totalSize) {
                throw IllegalArgumentException("invalid AXML chunk at $pos")
            }
            when (chunkType) {
                RES_STRING_POOL_TYPE -> strings = readStringPool(bytes, pos, headerSize, chunkSize)
                RES_XML_START_ELEMENT_TYPE -> {
                    if (headerSize < 16 || chunkSize < headerSize + 20) {
                        throw IllegalArgumentException("truncated AXML start element")
                    }
                    buf.position(pos + headerSize)
                    buf.int // namespace URI index
                    val elemName = strAt(buf.int)
                    val attrStart = buf.short.toInt() and 0xFFFF
                    val attrSize = buf.short.toInt() and 0xFFFF
                    val attrCount = buf.short.toInt() and 0xFFFF
                    if (attrCount > MAX_ATTRS) throw IllegalArgumentException("too many AXML attributes: $attrCount")
                    val attrsBase = pos.toLong() + headerSize + attrStart
                    if (attrSize >= 20 && attrsBase + attrCount.toLong() * attrSize <= pos.toLong() + chunkSize) {
                        var metaName: String? = null
                        var metaValue: String? = null
                        for (i in 0 until attrCount) {
                            val aOff = (attrsBase + i.toLong() * attrSize).toInt()
                            buf.position(aOff)
                            val ns = strAt(buf.int)
                            val name = strAt(buf.int) ?: continue
                            val rawIdx = buf.int
                            buf.short // typedValueSize
                            buf.get() // res0
                            val dataType = buf.get().toInt() and 0xFF
                            val data = buf.int
                            val isAndroid = ns == null || ns.isEmpty() || ns == ANDROID_NS
                            val value = strAt(rawIdx) ?: when (dataType) {
                                TYPE_STRING -> strAt(data)
                                TYPE_FLOAT -> java.lang.Float.intBitsToFloat(data).toString()
                                TYPE_INT_DEC -> data.toString()
                                TYPE_INT_HEX -> "0x" + Integer.toHexString(data)
                                TYPE_INT_BOOLEAN -> (data != 0).toString()
                                else -> null
                            }
                            when (elemName) {
                                "manifest" -> {
                                    if (name == "package" && ns.isNullOrEmpty()) pkg = value?.takeIf { it.isNotBlank() }
                                    else if (name == "versionName" && isAndroid) versionName = value?.takeIf { it.isNotBlank() }
                                }
                                "application" -> {
                                    if (name == "label" && isAndroid) label = value
                                }
                                "meta-data" -> {
                                    if (name == "name" && isAndroid) metaName = value?.trim()
                                    else if (name == "value" && isAndroid) metaValue = value?.trim()
                                }
                            }
                        }
                        if (elemName == "meta-data" && metaName != null && !metaValue.isNullOrEmpty()) {
                            when (metaName) {
                                "tachiyomi.extension.class" -> if (entryClass == null) entryClass = metaValue
                                "tachiyomi.extension.lib.version", "mihon.extension.lib.version" -> if (extLib == null) extLib = metaValue
                            }
                        }
                    }
                }
            }
            pos += chunkSize
        }
        return ManifestInfo(pkg, versionName, label, entryClass, extLib)
    }

    private fun readStringPool(bytes: ByteArray, pos: Int, headerSize: Int, chunkSize: Int): List<String> {
        if (headerSize < 28) throw IllegalArgumentException("truncated AXML string pool header")
        val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        buf.position(pos + 8)
        val stringCount = buf.int
        buf.int // styleCount
        val flags = buf.int
        val stringsStart = buf.int
        buf.int // stylesStart
        if (stringCount < 0 || stringCount > MAX_STRINGS) throw IllegalArgumentException("invalid string count: $stringCount")
        val offsetsPos = pos + headerSize
        val dataBase = pos + stringsStart
        val chunkEnd = pos + chunkSize
        if (offsetsPos.toLong() + stringCount.toLong() * 4 > chunkEnd || dataBase < pos || dataBase > chunkEnd) {
            throw IllegalArgumentException("AXML string pool out of bounds")
        }
        val isUtf8 = (flags and UTF8_FLAG) != 0
        val out = ArrayList<String>(stringCount)
        for (i in 0 until stringCount) {
            buf.position(offsetsPos + i * 4)
            val rel = buf.int
            val sPos = dataBase.toLong() + rel.toLong()
            if (rel < 0 || sPos >= chunkEnd) throw IllegalArgumentException("AXML string offset out of bounds")
            out += if (isUtf8) readUtf8String(bytes, sPos.toInt(), chunkEnd) else readUtf16String(bytes, sPos.toInt(), chunkEnd)
        }
        return out
    }

    private fun readUtf8String(bytes: ByteArray, start: Int, end: Int): String {
        var idx = start
        // UTF-16 length (1 or 2 bytes)
        if (idx >= end) throw IllegalArgumentException("truncated AXML UTF-8 length")
        if ((bytes[idx].toInt() and 0x80) != 0) idx += 2 else idx += 1
        // UTF-8 byte length (1 or 2 bytes)
        if (idx >= end) throw IllegalArgumentException("truncated AXML UTF-8 byte length")
        val b0 = bytes[idx].toInt() and 0xFF
        val byteLen = if ((b0 and 0x80) != 0) {
            if (idx + 1 >= end) throw IllegalArgumentException("truncated AXML UTF-8 length")
            val v = ((b0 and 0x7F) shl 8) or (bytes[idx + 1].toInt() and 0xFF)
            idx += 2
            v
        } else {
            idx += 1
            b0
        }
        if (idx.toLong() + byteLen > end) throw IllegalArgumentException("truncated AXML UTF-8 string")
        return String(bytes, idx, byteLen, Charsets.UTF_8)
    }

    private fun readUtf16String(bytes: ByteArray, start: Int, end: Int): String {
        val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        if (start + 2 > end) throw IllegalArgumentException("truncated AXML UTF-16 length")
        buf.position(start)
        val u0 = buf.short.toInt() and 0xFFFF
        val charLen = if ((u0 and 0x8000) != 0) {
            if (start + 4 > end) throw IllegalArgumentException("truncated AXML UTF-16 length")
            val u1 = buf.short.toInt() and 0xFFFF
            ((u0 and 0x7FFF) shl 16) or u1
        } else {
            u0
        }
        val byteStart = buf.position()
        val byteLen = charLen.toLong() * 2
        if (byteStart.toLong() + byteLen > end) throw IllegalArgumentException("truncated AXML UTF-16 string")
        return String(bytes, byteStart, byteLen.toInt(), Charsets.UTF_16LE)
    }
}
