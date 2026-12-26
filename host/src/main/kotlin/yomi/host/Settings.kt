package yomi.host

import android.app.Application
import android.content.Context
import android.content.SharedPreferences
import androidx.preference.EditTextPreference
import androidx.preference.ListPreference
import androidx.preference.MultiSelectListPreference
import androidx.preference.Preference
import androidx.preference.PreferenceCategory
import androidx.preference.PreferenceGroup
import androidx.preference.PreferenceScreen
import androidx.preference.SeekBarPreference
import androidx.preference.TwoStatePreference
import eu.kanade.tachiyomi.source.ConfigurableSource
import eu.kanade.tachiyomi.source.Source
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.put

/** Where Mihon keeps a source's settings, so extensions read the same file whichever way it was written. */
private fun prefs(source: Source) = Application().getSharedPreferences("source_${source.id}", Context.MODE_PRIVATE)

private data class PrefEntry(
    val pref: Preference,
    val ancestors: List<PreferenceGroup>,
    val category: String?,
) {
    fun isEffectivelyEnabled(): Boolean = ancestors.all { it.hostEnabled() } && pref.hostEnabled()
}

/** Builds the extension's settings screen fresh, flattening PreferenceCategory/PreferenceGroup trees safely. */
private fun screen(source: Source): List<PrefEntry> {
    val root = PreferenceScreen(Application())
    (source as? ConfigurableSource)?.setupPreferenceScreen(root) ?: return emptyList()
    val out = mutableListOf<PrefEntry>()
    val visited = java.util.Collections.newSetFromMap(java.util.IdentityHashMap<PreferenceGroup, Boolean>())
    fun collect(group: PreferenceGroup, ancestors: List<PreferenceGroup>, category: String?) {
        if (!visited.add(group)) return
        val nextAncestors = ancestors + group
        for (pref in group.hostPreferences()) {
            if (!pref.hostVisible()) continue
            if (pref is PreferenceGroup) {
                val catTitle = (pref as? PreferenceCategory)?.title?.toString()?.takeIf { it.isNotBlank() } ?: category
                collect(pref, nextAncestors, catTitle)
            } else if (!pref.key.isNullOrBlank()) {
                out.add(PrefEntry(pref, nextAncestors, category))
            }
        }
    }
    collect(root, emptyList(), null)
    return out
}

private fun strings(a: Array<CharSequence?>?) =
    JsonArray(a?.map { JsonPrimitive(it?.toString() ?: "") } ?: emptyList())

private fun hydrateCurrentValue(pref: Preference, p: SharedPreferences): Any? {
    val key = pref.key ?: return null
    val default = pref.hostDefaultValue()
    return when (pref) {
        is TwoStatePreference -> {
            val v = p.getBoolean(key, default as? Boolean ?: pref.isChecked)
            pref.isChecked = v
            v
        }
        is ListPreference -> {
            val v = p.getString(key, default as? String ?: pref.value) ?: ""
            pref.value = v
            v
        }
        is MultiSelectListPreference -> {
            @Suppress("UNCHECKED_CAST")
            val chosen = p.getStringSet(key, default as? Set<String> ?: pref.values) ?: emptySet()
            pref.values = chosen
            chosen
        }
        is EditTextPreference -> {
            val v = p.getString(key, default as? String ?: pref.text) ?: ""
            pref.text = v
            v
        }
        is SeekBarPreference -> {
            val fallback = (default as? Number)?.toInt() ?: pref.value
            val v = p.getInt(key, fallback).coerceIn(pref.min, pref.max)
            pref.value = v
            v
        }
        else -> null
    }
}

/** The source's settings and their current values, for the app to draw. */
fun settingsOf(source: Source): JsonElement {
    val p = prefs(source)
    return JsonArray(screen(source).map { entry ->
        val pref = entry.pref
        val key = pref.key ?: return@map buildJsonObject {}
        val current = hydrateCurrentValue(pref, p)
        buildJsonObject {
            put("key", key)
            put("title", pref.title?.toString() ?: key)
            val summary = runCatching { pref.hostSummary()?.toString() }.getOrNull() ?: pref.summary?.toString().orEmpty()
            put("summary", summary)
            put("enabled", entry.isEffectivelyEnabled())
            if (entry.category != null) put("category", entry.category)
            val isPlainClickable = pref !is TwoStatePreference &&
                pref !is ListPreference &&
                pref !is MultiSelectListPreference &&
                pref !is EditTextPreference &&
                pref !is SeekBarPreference
            if (isPlainClickable && pref.hostClickListener() != null) put("clickable", true)
            when (pref) {
                is TwoStatePreference -> {
                    put("type", "switch")
                    put("value", current as? Boolean ?: false)
                    pref.summaryOn?.let { put("summaryOn", it.toString()) }
                    pref.summaryOff?.let { put("summaryOff", it.toString()) }
                }
                is ListPreference -> {
                    put("type", "list")
                    put("entries", strings(pref.entries))
                    put("values", strings(pref.entryValues))
                    put("value", current as? String ?: "")
                }
                is MultiSelectListPreference -> {
                    put("type", "multi")
                    put("entries", strings(pref.entries))
                    put("values", strings(pref.entryValues))
                    val chosen = (current as? Set<*>)?.filterIsInstance<String>() ?: emptyList()
                    put("value", JsonArray(chosen.map { JsonPrimitive(it) }))
                }
                is EditTextPreference -> {
                    put("type", "text")
                    put("value", current as? String ?: "")
                    pref.dialogMessage?.let { put("message", it.toString()) }
                }
                is SeekBarPreference -> {
                    put("type", "seekbar")
                    put("min", pref.min)
                    put("max", pref.max)
                    put("increment", pref.seekBarIncrement)
                    put("value", current as? Int ?: pref.min)
                }
                else -> put("type", "info")
            }
        }
    })
}

/** Saves one setting the way the extension's own screen would, building the preference tree only once. */
fun setSetting(source: Source, key: String, value: JsonElement): JsonElement {
    val entries = screen(source)
    val entry = entries.firstOrNull { it.pref.key == key } ?: throw IllegalArgumentException("no setting $key")
    if (!entry.isEffectivelyEnabled()) return JsonPrimitive(false)
    val pref = entry.pref
    val store = prefs(source)
    hydrateCurrentValue(pref, store)
    val prim = (value as? JsonPrimitive)?.takeIf { it !is JsonNull }
    val isPlainClickable = pref !is TwoStatePreference &&
        pref !is ListPreference &&
        pref !is MultiSelectListPreference &&
        pref !is EditTextPreference &&
        pref !is SeekBarPreference
    if (isPlainClickable) {
        val click = pref.hostClickListener() ?: return JsonPrimitive(false)
        if (!click.onPreferenceClick(pref)) return JsonPrimitive(false)
        return buildJsonObject {
            put("enabled", buildJsonObject { entries.forEach { e -> e.pref.key?.let { put(it, e.isEffectivelyEnabled()) } } })
        }
    }
    val newValue: Any = when (pref) {
        is TwoStatePreference -> prim?.booleanOrNull ?: throw IllegalArgumentException("expected true or false")
        is MultiSelectListPreference -> {
            val arr = value as? JsonArray ?: throw IllegalArgumentException("expected array")
            val chosen = arr.map {
                (it as? JsonPrimitive)?.takeIf { p -> p !is JsonNull && p.isString }?.contentOrNull
                    ?: throw IllegalArgumentException("expected string array")
            }.toSet()
            val allowed = pref.entryValues.mapNotNull { it?.toString() }.toSet()
            if (allowed.isNotEmpty() && !allowed.containsAll(chosen)) {
                throw IllegalArgumentException("invalid option in selection for $key")
            }
            chosen
        }
        is ListPreference -> {
            val str = if (value is JsonNull) "" else prim?.takeIf { it.isString }?.contentOrNull
                ?: throw IllegalArgumentException("expected string")
            val allowed = pref.entryValues.mapNotNull { it?.toString() }
            if (allowed.isNotEmpty() && str !in allowed) {
                throw IllegalArgumentException("invalid option '$str' for $key")
            }
            str
        }
        is SeekBarPreference -> {
            val num = prim?.intOrNull ?: throw IllegalArgumentException("expected integer")
            if (num < pref.min || num > pref.max) {
                throw IllegalArgumentException("value $num out of range ${pref.min}..${pref.max} for $key")
            }
            num
        }
        else -> if (value is JsonNull) "" else prim?.takeIf { it.isString }?.contentOrNull ?: throw IllegalArgumentException("expected string")
    }
    // An extension can refuse a value, as on Android.
    if (pref.hostChangeListener()?.onPreferenceChange(pref, newValue) == false) return JsonPrimitive(false)
    val edit = store.edit()
    when (newValue) {
        is Boolean -> edit.putBoolean(key, newValue)
        is Int -> edit.putInt(key, newValue)
        is Set<*> -> {
            @Suppress("UNCHECKED_CAST")
            edit.putStringSet(key, newValue as Set<String>)
        }
        else -> edit.putString(key, newValue.toString())
    }
    if (!edit.commit()) {
        return JsonPrimitive(false)
    }
    @Suppress("UNCHECKED_CAST")
    when (newValue) {
        is Boolean -> (pref as TwoStatePreference).isChecked = newValue
        is Int -> (pref as SeekBarPreference).value = newValue
        is Set<*> -> (pref as MultiSelectListPreference).values = newValue as Set<String>
        else -> {
            val s = newValue.toString()
            if (pref is ListPreference) pref.value = s
            else if (pref is EditTextPreference) pref.text = s
        }
    }
    return buildJsonObject {
        put("enabled", buildJsonObject { entries.forEach { e -> e.pref.key?.let { put(it, e.isEffectivelyEnabled()) } } })
    }
}
