package android.icu.text;

import java.text.CharacterIterator;
import java.text.CollationElementIterator;
import java.text.StringCharacterIterator;

/** Finds the pattern in the target using collator elements (avoiding O(N*M^2) substring scans and int overflows). */
public final class StringSearch {
    public static final int DONE = -1;
    private String pattern = "";
    private String target = "";
    private final RuleBasedCollator collator;
    private boolean overlapping;
    private int pos;
    private int matchStart = DONE;
    private int matchLength;
    private int[] patternElements = new int[0];
    private int[] targetElements = new int[0];
    private int[] targetStarts = new int[0];
    private int[] targetEnds = new int[0];
    private int targetElemCount;
    private int targetCursor;
    private int lastStrength = -1;
    private int lastDecomp = -1;

    public StringSearch(String pattern, CharacterIterator target, RuleBasedCollator collator) {
        this.collator = collator;
        setPattern(pattern);
        setTarget(target);
    }

    public void setPattern(String p) {
        pattern = p == null ? "" : p;
        recompileAll();
        reset();
    }

    private void syncCollatorConfig() {
        if (collator != null && collator.base != null) {
            int s = collator.base.getStrength();
            int d = collator.base.getDecomposition();
            if (s != lastStrength || d != lastDecomp) {
                recompileAll();
                targetCursor = 0;
            }
        }
    }

    private void recompileAll() {
        if (collator != null && collator.base != null) {
            lastStrength = collator.base.getStrength();
            lastDecomp = collator.base.getDecomposition();
        }
        patternElements = compileElements(pattern);
        compileTarget();
    }

    public void setTarget(CharacterIterator it) {
        if (it == null) {
            target = "";
        } else {
            StringBuilder b = new StringBuilder();
            for (char c = it.first(); c != CharacterIterator.DONE; c = it.next()) b.append(c);
            target = b.toString();
        }
        compileTarget();
        reset();
    }

    public void setOverlapping(boolean allow) { overlapping = allow; }
    public void reset() {
        pos = 0;
        targetCursor = 0;
        matchStart = DONE;
        matchLength = 0;
    }
    public int first() { reset(); return next(); }

    private int maskElement(int ce) {
        if (collator == null || collator.base == null) return ce;
        return switch (collator.base.getStrength()) {
            case java.text.Collator.PRIMARY -> ce & 0xffff0000;
            case java.text.Collator.SECONDARY -> ce & 0xffffff00;
            default -> ce;
        };
    }

    private int[] compileElements(String s) {
        if (s.isEmpty() || collator == null || !(collator.base instanceof java.text.RuleBasedCollator rbc)) {
            return new int[0];
        }
        CollationElementIterator it = rbc.getCollationElementIterator(new StringCharacterIterator(s));
        int[] buf = new int[Math.max(4, s.length())];
        int len = 0;
        int ce;
        while ((ce = it.next()) != CollationElementIterator.NULLORDER) {
            int masked = maskElement(ce);
            if (masked == 0) continue;
            if (len == buf.length) buf = java.util.Arrays.copyOf(buf, buf.length * 2);
            buf[len++] = masked;
        }
        return java.util.Arrays.copyOf(buf, len);
    }

    private void compileTarget() {
        targetElemCount = 0;
        if (target.isEmpty() || collator == null || !(collator.base instanceof java.text.RuleBasedCollator rbc)) {
            targetElements = new int[0];
            targetStarts = new int[0];
            targetEnds = new int[0];
            return;
        }
        CollationElementIterator it = rbc.getCollationElementIterator(target);
        int cap = Math.max(16, target.length());
        int[] elems = new int[cap];
        int[] starts = new int[cap];
        int[] ends = new int[cap];
        int len = 0;
        int ceStart = it.getOffset();
        int prevSpanStart = 0;
        int prevSpanEnd = 0;
        int ce;
        while ((ce = it.next()) != CollationElementIterator.NULLORDER) {
            int ceEnd = it.getOffset();
            int spanStart = ceStart;
            int spanEnd = ceEnd;
            // Expanding characters (e.g. 'ß' -> 's','s') emit follow-up CEs with empty [ceEnd, ceEnd] spans.
            if (spanEnd <= spanStart && prevSpanEnd > prevSpanStart) {
                spanStart = prevSpanStart;
                spanEnd = prevSpanEnd;
            } else if (spanEnd > spanStart) {
                prevSpanStart = spanStart;
                prevSpanEnd = spanEnd;
            }
            int masked = maskElement(ce);
            if (masked != 0) {
                if (len == elems.length) {
                    int nextCap = elems.length * 2;
                    elems = java.util.Arrays.copyOf(elems, nextCap);
                    starts = java.util.Arrays.copyOf(starts, nextCap);
                    ends = java.util.Arrays.copyOf(ends, nextCap);
                }
                elems[len] = masked;
                starts[len] = spanStart;
                ends[len] = spanEnd;
                len++;
            }
            ceStart = ceEnd;
        }
        targetElements = elems;
        targetStarts = starts;
        targetEnds = ends;
        targetElemCount = len;
    }

    public int next() {
        if (pattern.isEmpty() || collator == null || collator.base == null || pos >= target.length()) {
            matchStart = DONE;
            matchLength = 0;
            return DONE;
        }
        syncCollatorConfig();
        if (!(collator.base instanceof java.text.RuleBasedCollator)) {
            return nextFallback();
        }
        int patCount = patternElements.length;
        int len = targetElemCount;
        if (patCount == 0 || len == 0) {
            matchStart = DONE;
            matchLength = 0;
            return DONE;
        }
        int n = target.length();
        boolean checkIdentical = collator.base.getStrength() == java.text.Collator.IDENTICAL;
        for (int i = targetCursor; i <= len - patCount; i++) {
            int s = targetStarts[i];
            if (s < pos) continue;
            // Don't start or end in the middle of an expanding character (e.g. half of 'ß').
            if (i > 0 && targetStarts[i] == targetStarts[i - 1] && targetEnds[i] == targetEnds[i - 1]) continue;
            int endIdx = i + patCount - 1;
            if (endIdx + 1 < len && targetStarts[endIdx] == targetStarts[endIdx + 1] && targetEnds[endIdx] == targetEnds[endIdx + 1]) continue;
            boolean ok = true;
            for (int j = 0; j < patCount; j++) {
                if (targetElements[i + j] != patternElements[j]) {
                    ok = false;
                    break;
                }
            }
            if (!ok) continue;
            int e = targetEnds[endIdx];
            // Include trailing non-spacing combining marks ignored at PRIMARY/SECONDARY strength (e.g. NFD "e\u0301").
            if (collator.base.getStrength() <= java.text.Collator.SECONDARY) {
                while (e < n) {
                    int cp = target.codePointAt(e);
                    if (Character.getType(cp) != Character.NON_SPACING_MARK) break;
                    e += Character.charCount(cp);
                }
            }
            if (e <= s || e > n) continue;
            if (checkIdentical && !collator.base.equals(target.substring(s, e), pattern)) continue;
            matchStart = s;
            matchLength = e - s;
            pos = overlapping ? s + Character.charCount(target.codePointAt(s)) : e;
            targetCursor = overlapping ? i + 1 : endIdx + 1;
            return s;
        }
        matchStart = DONE;
        matchLength = 0;
        pos = n;
        targetCursor = len;
        return DONE;
    }

    private int nextFallback() {
        int n = target.length();
        long maxSpan = (long) pattern.length() * 2L + 2L;
        for (int i = pos; i < n; ) {
            int step = Character.charCount(target.codePointAt(i));
            int max = (int) Math.min((long) n, (long) i + maxSpan);
            for (int end = i + step; end <= max; ) {
                if (collator.base.equals(target.substring(i, end), pattern)) {
                    matchStart = i;
                    matchLength = end - i;
                    pos = overlapping ? i + step : end;
                    return i;
                }
                if (end >= max) break;
                end += Character.charCount(target.codePointAt(end));
            }
            i += step;
        }
        matchStart = DONE;
        matchLength = 0;
        pos = n;
        return DONE;
    }

    public int getMatchStart() { return matchStart; }
    public int getMatchLength() { return matchLength; }
    public String getMatchedText() { return matchStart == DONE ? null : target.substring(matchStart, matchStart + matchLength); }
}
