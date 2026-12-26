package yomi.host

import eu.kanade.tachiyomi.source.model.Filter
import eu.kanade.tachiyomi.source.model.FilterList
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.put

/** A source's filters as JSON for the app. The app sends the same shape back and [applyJson] copies the states over by position. */
fun FilterList.toJson(): JsonArray = JsonArray(map { it.filterJson() })

private fun Filter<*>.filterJson(): JsonObject = buildJsonObject {
    put("name", name)
    when (val f = this@filterJson) {
        is Filter.Header -> put("type", "header")
        is Filter.Separator -> put("type", "separator")
        is Filter.Select<*> -> {
            put("type", "select")
            put("values", JsonArray(f.values.map { JsonPrimitive(it.toString()) }))
            put("state", f.state)
        }
        is Filter.Text -> {
            put("type", "text")
            put("state", f.state)
        }
        is Filter.CheckBox -> {
            put("type", "checkbox")
            put("state", f.state)
        }
        is Filter.TriState -> {
            put("type", "tristate")
            put("state", f.state)
        }
        is Filter.Group<*> -> {
            put("type", "group")
            put("filters", JsonArray(f.state.mapNotNull { (it as? Filter<*>)?.filterJson() }))
        }
        is Filter.Sort -> {
            put("type", "sort")
            put("values", JsonArray(f.values.map { JsonPrimitive(it) }))
            put("state", f.state?.let { s -> buildJsonObject { put("index", s.index); put("ascending", s.ascending) } } ?: JsonNull)
        }
    }
}

fun FilterList.applyJson(states: JsonArray) {
    zip(states).forEach { (f, s) -> (s as? JsonObject)?.let { f.applyState(it) } }
}

private fun JsonElement?.asNonNullPrimitive(): JsonPrimitive? =
    (this as? JsonPrimitive)?.takeIf { it !is JsonNull }

private fun Filter<*>.applyState(s: JsonObject) {
    val st = s["state"]
    val prim = st.asNonNullPrimitive()
    when (val f = this) {
        is Filter.Select<*> -> {
            if (f.values.isEmpty()) return
            prim?.takeIf { !it.isString }?.intOrNull?.let { f.state = it.coerceIn(0, f.values.size - 1) }
        }
        is Filter.Text -> prim?.takeIf { it.isString }?.contentOrNull?.let { f.state = it }
        is Filter.CheckBox -> prim?.takeIf { !it.isString }?.booleanOrNull?.let { f.state = it }
        is Filter.TriState -> prim?.takeIf { !it.isString }?.intOrNull?.let { f.state = it.coerceIn(0, 2) }
        is Filter.Group<*> -> (s["filters"] as? JsonArray)?.let { arr ->
            f.state.zip(arr).forEach { (c, cs) ->
                (cs as? JsonObject)?.let { (c as? Filter<*>)?.applyState(it) }
            }
        }
        is Filter.Sort -> {
            val obj = st as? JsonObject ?: return
            if (f.values.isEmpty()) return
            val index = obj["index"].asNonNullPrimitive()?.takeIf { !it.isString }?.intOrNull ?: return
            val asc = obj["ascending"].asNonNullPrimitive()?.takeIf { !it.isString }?.booleanOrNull ?: (f.state?.ascending ?: true)
            f.state = Filter.Sort.Selection(index.coerceIn(0, f.values.size - 1), asc)
        }
        else -> {}
    }
}
