package yomi.host;

import static org.junit.jupiter.api.Assertions.*;

import android.app.Application;
import android.app.Dialog;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ColorMatrix;
import android.graphics.Paint;
import android.graphics.Rect;
import android.icu.text.BreakIterator;
import android.icu.text.RuleBasedCollator;
import android.icu.text.StringSearch;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.text.Editable;
import android.text.Html;
import android.text.Layout;
import android.text.StaticLayout;
import android.text.TextPaint;
import android.text.TextWatcher;
import android.util.Base64;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.URLUtil;
import android.widget.EditText;
import android.widget.TextView;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.IntBuffer;
import java.nio.charset.Charset;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.text.StringCharacterIterator;
import java.util.ArrayList;
import java.util.Locale;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.zip.ZipEntry;
import java.util.zip.ZipOutputStream;
import me.zhanghai.android.libarchive.Archive;
import me.zhanghai.android.libarchive.ArchiveEntry;
import org.junit.jupiter.api.Test;

class HostShims31dTest {
    @Test
    void bitmapHandlesRgb565EndiannessOverflowAndRecycle() {
        assertThrows(IllegalArgumentException.class, () -> Bitmap.createBitmap(50000, 50000, Bitmap.Config.ARGB_8888));
        assertThrows(IllegalArgumentException.class, () -> Bitmap.createBitmap(1_073_741_824, 1_073_741_824, Bitmap.Config.RGBA_F16));
        assertThrows(IllegalArgumentException.class, () -> Bitmap.createBitmap(1_500_000_000, 1_600_000_000, Bitmap.Config.ARGB_8888));
        assertThrows(IllegalArgumentException.class, () -> Bitmap.createBitmap(16384, 16384, Bitmap.Config.ALPHA_8));
        assertThrows(IllegalArgumentException.class, () -> Bitmap.createBitmap(0, 4, Bitmap.Config.ARGB_8888));

        Bitmap rgb565 = Bitmap.createBitmap(4, 2, Bitmap.Config.RGB_565);
        assertFalse(rgb565.hasAlpha());
        assertEquals(8, rgb565.getRowBytes());
        assertEquals(16, rgb565.getByteCount());
        rgb565.setPixel(0, 0, 0xFFFF0000);
        assertThrows(IllegalArgumentException.class, () -> rgb565.copyPixelsFromBuffer(IntBuffer.allocate(8)));
        assertThrows(RuntimeException.class, () -> rgb565.copyPixelsToBuffer(ByteBuffer.allocate(4)));
        ByteBuffer s565 = ByteBuffer.allocate(16);
        rgb565.copyPixelsToBuffer(s565);
        s565.flip();
        Bitmap rgb565Copy = Bitmap.createBitmap(4, 2, Bitmap.Config.RGB_565);
        rgb565Copy.copyPixelsFromBuffer(s565);
        assertEquals(0xFFFF0000, rgb565Copy.getPixel(0, 0));

        // Big-endian IntBuffer round-trip (R,G,B,A bytes -> 0xRRGGBBAA).
        Bitmap be = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888);
        be.setPixel(0, 0, 0x80112233);
        IntBuffer beBuf = ByteBuffer.allocate(4).order(ByteOrder.BIG_ENDIAN).asIntBuffer();
        be.copyPixelsToBuffer(beBuf);
        assertEquals(0x11223380, beBuf.get(0));
        beBuf.rewind();
        Bitmap be2 = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888);
        be2.copyPixelsFromBuffer(beBuf);
        assertEquals(0x80112233, be2.getPixel(0, 0));

        // WebP fallback produces readable PNG; recycled bitmap rejects operations while preserving dimensions.
        ByteArrayOutputStream webpOut = new ByteArrayOutputStream();
        assertTrue(be2.compress(Bitmap.CompressFormat.WEBP, 80, webpOut));
        assertNotNull(BitmapFactory.decodeByteArray(webpOut.toByteArray(), 0, webpOut.size()));

        rgb565.recycle();
        assertTrue(rgb565.isRecycled());
        assertEquals(4, rgb565.getWidth());
        assertThrows(IllegalStateException.class, () -> rgb565.getPixel(0, 0));
        assertThrows(IllegalStateException.class, () -> new Canvas(rgb565));
        assertThrows(IllegalStateException.class, () -> rgb565.compress(Bitmap.CompressFormat.PNG, 100, new ByteArrayOutputStream()));
    }

    @Test
    void bitmapFactoryRoundsSampleSizeResetsOnFailAndNormalizesMime() {
        Bitmap src = Bitmap.createBitmap(8, 8, Bitmap.Config.ARGB_8888);
        ByteArrayOutputStream png = new ByteArrayOutputStream();
        assertTrue(src.compress(Bitmap.CompressFormat.PNG, 100, png));
        byte[] bytes = png.toByteArray();

        BitmapFactory.Options opts = new BitmapFactory.Options();
        opts.inSampleSize = 3; // rounds down to power-of-2: 2
        Bitmap decoded = BitmapFactory.decodeByteArray(bytes, 0, bytes.length, opts);
        assertNotNull(decoded);
        assertEquals(4, decoded.getWidth());
        assertEquals(4, decoded.getHeight());
        assertEquals(4, opts.outWidth);
        assertEquals(4, opts.outHeight);
        assertEquals("image/png", opts.outMimeType);

        // Failing decode clears stale dimensions & mime.
        assertNull(BitmapFactory.decodeByteArray(new byte[] { 1, 2, 3 }, 0, 3, opts));
        assertEquals(-1, opts.outWidth);
        assertEquals(-1, opts.outHeight);
        assertNull(opts.outMimeType);

        // Null/invalid offset guarded.
        assertNull(BitmapFactory.decodeByteArray(bytes, -1, 4, opts));
        assertNull(BitmapFactory.decodeByteArray(null, 0, 0, opts));
    }

    @Test
    void canvasColorColorMatrixAndDecodersWorkSafely() {
        Bitmap bmp = Bitmap.createBitmap(10, 10, Bitmap.Config.ARGB_8888);
        Canvas c = new Canvas(bmp);
        assertTrue(c.clipRect(0, 0, 5, 5));
        assertFalse(c.clipRect(6, 6, 9, 9));
        c.drawText("hi", 1, 5, new Paint());
        c.dispose();
        assertThrows(IllegalStateException.class, () -> c.drawColor(Color.RED));

        assertEquals(0xFFFF0000, Color.parseColor("RED"));
        assertEquals(Color.GRAY, Color.parseColor("grey"));
        assertEquals(0xFF112233, Color.parseColor("#112233"));
        assertEquals(0x80112233, Color.parseColor("#80112233"));
        assertThrows(IllegalArgumentException.class, () -> Color.parseColor("#123"));
        assertThrows(IllegalArgumentException.class, () -> Color.parseColor("112233"));
        assertThrows(IllegalArgumentException.class, () -> Color.parseColor("#-12345"));

        // ColorMatrix rounds instead of truncating (100 * 0.506 = 50.6 -> 51).
        ColorMatrix cm = new ColorMatrix(new float[] {
            0.506f, 0, 0, 0, 0,
            0, 1, 0, 0, 0,
            0, 0, 1, 0, 0,
            0, 0, 0, 1, 0,
        });
        Paint p = new Paint();
        p.setColorFilter(new android.graphics.ColorMatrixColorFilter(cm));
        Bitmap cmSrc = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888);
        cmSrc.setPixel(0, 0, Color.rgb(100, 0, 0));
        Bitmap cmDst = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888);
        new Canvas(cmDst).drawBitmap(cmSrc, 0, 0, p);
        assertEquals(51, Color.red(cmDst.getPixel(0, 0)));

        // ImageDecoder bounds clamping & recycle safety.
        ByteArrayOutputStream png = new ByteArrayOutputStream();
        assertTrue(Bitmap.createBitmap(6, 6, Bitmap.Config.ARGB_8888).compress(Bitmap.CompressFormat.PNG, 100, png));
        var d1 = tachiyomi.decoder.ImageDecoder.Companion.newInstance(new java.io.ByteArrayInputStream(png.toByteArray()), false, null);
        assertNotNull(d1);
        assertNull(d1.decode(new Rect(10, 10, 20, 20), 1));
        Bitmap cropped = d1.decode(new Rect(-2, -2, 4, 4), 1);
        assertNotNull(cropped);
        assertEquals(4, cropped.getWidth());
        d1.recycle();
        assertEquals(6, d1.getWidth());
        assertNull(d1.decode(null, 1));

        try (var d2 = ca.mpreg.imagedecoder.ImageDecoder.Companion.open(new java.io.ByteArrayInputStream(png.toByteArray()), false)) {
            assertNotNull(d2);
            var frame = d2.decodeNext();
            assertNotNull(frame);
            assertEquals(6 * 6 * 4, frame.getImage().remaining());
            assertNull(d2.decodeNext());
        }
    }

    @Test
    void archiveHandlesShiftJisAndReopenWithoutLeaking() throws Exception {
        File dir = Files.createTempDirectory("arc-sjis").toFile();
        File cbz = new File(dir, "jp.cbz");
        Charset sjis = Charset.isSupported("MS932") ? Charset.forName("MS932") : Charset.forName("Shift_JIS");
        String jpName = "第1話.jpg";
        try (ZipOutputStream z = new ZipOutputStream(new FileOutputStream(cbz), sjis)) {
            z.putNextEntry(new ZipEntry(jpName));
            z.write("ok".getBytes(StandardCharsets.UTF_8));
        }
        long a = Archive.readNew();
        try {
            Archive.readOpenFileName(a, (cbz.getPath() + "\0").getBytes(StandardCharsets.UTF_8), 4096);
            long e = Archive.readNextHeader(a);
            assertNotEquals(0L, e);
            assertEquals(jpName, ArchiveEntry.pathnameUtf8(e));

            // Explicit setCharset + reopen closes previous handle cleanly.
            Archive.setCharset(a, "Shift_JIS\0".getBytes(StandardCharsets.UTF_8));
            Archive.readOpenFileName(a, (cbz.getPath() + "\0").getBytes(StandardCharsets.UTF_8), 4096);
            long e2 = Archive.readNextHeader(a);
            assertEquals(jpName, ArchiveEntry.pathnameUtf8(e2));
            // Clearing charset restores auto-detect.
            Archive.setCharset(a, null);
        } finally {
            Archive.readFree(a);
            cbz.delete();
            dir.delete();
        }
    }

    @Test
    void uriPreservesPercent2fHandlesUnescapedCharsAndMalformedQuery() {
        Uri u = Uri.parse("https://example.com/a%2Fb/c+d|e?k=hello%20world&includedTags[]=abc&bad=%ZZ&empty=&flag");
        assertEquals("example.com", u.getHost());
        assertEquals(java.util.List.of("a/b", "c+d|e"), u.getPathSegments());
        assertEquals("hello world", u.getQueryParameter("k"));
        assertEquals("abc", u.getQueryParameter("includedTags[]"));
        assertEquals("%ZZ", u.getQueryParameter("bad"));
        assertEquals("", u.getQueryParameter("empty"));
        assertEquals("", u.getQueryParameter("flag"));
        assertNull(u.getQueryParameter("missing"));
        assertEquals("", Uri.parse(null).toString());
    }

    @Test
    void looperHandlerTokenFilterOverflowQuitSafelyAndClockWork() throws Exception {
        assertTrue(SystemClock.uptimeMillis() >= 0L);
        assertTrue(SystemClock.elapsedRealtime() >= 0L);

        HandlerThread ht = new HandlerThread("test-looper");
        ht.start();
        try {
            Looper looper = ht.getLooper();
            assertNotNull(looper);
            Handler h = new Handler(looper);

            AtomicInteger kept = new AtomicInteger();
            AtomicInteger removed = new AtomicInteger();
            Object tokA = new Object();
            Object tokB = new Object();
            CountDownLatch done = new CountDownLatch(1);
            Runnable farTask = () -> {};
            assertTrue(h.postDelayed(farTask, Long.MAX_VALUE)); // must not overflow to negative
            h.postDelayed(removed::incrementAndGet, tokA, 50L);
            h.postDelayed(kept::incrementAndGet, tokB, 50L);
            h.removeCallbacksAndMessages(tokA);
            h.postDelayed(done::countDown, 120L);
            assertTrue(done.await(3, TimeUnit.SECONDS));
            assertEquals(0, removed.get());
            assertEquals(1, kept.get());
            assertTrue(h.hasCallbacks(farTask));

            // quitSafely() drops far-future delayed tasks immediately instead of hanging forever.
            assertTrue(ht.quitSafely());
            ht.join(2_000L);
            assertFalse(ht.isAlive());
        } finally {
            ht.quit();
        }
    }

    @Test
    void breakIteratorStringSearchBundlePfdHtmlAndStaticLayout() throws Exception {
        BreakIterator bi = BreakIterator.getWordInstance(Locale.ROOT);
        bi.setText("123 abc");
        assertEquals(0, bi.first());
        assertTrue(bi.next() > 0);
        assertEquals(BreakIterator.WORD_NUMBER, bi.getRuleStatus());
        bi.setText("xyz");
        bi.first();
        assertTrue(bi.next() > 0);
        assertEquals(BreakIterator.WORD_LETTER, bi.getRuleStatus());

        var coll = (RuleBasedCollator) android.icu.text.Collator.getInstance(Locale.ROOT);
        coll.setStrength(android.icu.text.Collator.PRIMARY);
        StringSearch ss = new StringSearch("cafe", new StringCharacterIterator("my Café shop"), coll);
        assertEquals(3, ss.first());
        assertEquals("Café", ss.getMatchedText());
        assertEquals(StringSearch.DONE, ss.next());
        assertEquals(0, ss.getMatchLength());

        // NFD decomposed combining mark stays attached; changing strength invalidates cache; no bogus 'ß' half-match.
        StringSearch nfd = new StringSearch("cafe", new StringCharacterIterator("my Cafe\u0301 shop"), coll);
        assertEquals(3, nfd.first());
        assertEquals("Cafe\u0301", nfd.getMatchedText());
        StringSearch sz = new StringSearch("se", new StringCharacterIterator("straße"), coll);
        assertEquals(StringSearch.DONE, sz.first());
        coll.setStrength(android.icu.text.Collator.IDENTICAL);
        assertEquals(StringSearch.DONE, ss.first());

        Bundle b = new Bundle();
        b.put("notList", 123);
        assertNull(b.getStringArrayList("notList"));
        assertNull(b.getParcelable("notList"));
        ArrayList<String> valid = new ArrayList<>();
        valid.add("ok");
        b.putStringArrayList("list", valid);
        assertEquals(valid, b.getStringArrayList("list"));

        File missing = File.createTempFile("pfd-miss", ".bin");
        try {
            assertTrue(missing.delete());
            assertThrows(FileNotFoundException.class, () -> ParcelFileDescriptor.open(missing, ParcelFileDescriptor.MODE_READ_WRITE));
            ParcelFileDescriptor pfdClosed;
            try (ParcelFileDescriptor pfd = ParcelFileDescriptor.open(missing, ParcelFileDescriptor.MODE_READ_WRITE | ParcelFileDescriptor.MODE_CREATE)) {
                assertEquals(missing, ParcelFileDescriptor.fileOf(pfd.getFd()));
                pfdClosed = pfd;
            }
            assertThrows(IllegalStateException.class, pfdClosed::getFd);
        } finally {
            missing.delete();
        }

        assertEquals("a\nb\nc", Html.fromHtml("<p>a</p>\n<p>b<br>c</p>", Html.FROM_HTML_MODE_LEGACY).toString());
        assertEquals("a\n\nb", Html.fromHtml("a<br><br>b", Html.FROM_HTML_MODE_LEGACY).toString());
        assertEquals("", Html.escapeHtml(null));

        TextPaint tp = new TextPaint();
        tp.setTextSize(16f);
        tp.setTextAlign(Paint.Align.CENTER);
        StaticLayout sl = StaticLayout.Builder.obtain("😀😀😀😀", 0, 8, tp, 20).setMaxLines(2).build();
        assertTrue(sl.getLineCount() <= 2);
        assertEquals(0, StaticLayout.Builder.obtain("hello", 0, 5, tp, 100).setMaxLines(0).build().getLineCount());
        // No lone UTF-16 surrogates across line breaks.
        for (String line : sl.getText().toString().split("\n", -1)) {
            for (int i = 0; i < line.length(); i++) {
                char ch = line.charAt(i);
                if (Character.isHighSurrogate(ch)) {
                    assertTrue(i + 1 < line.length() && Character.isLowSurrogate(line.charAt(i + 1)));
                    i++;
                } else {
                    assertFalse(Character.isLowSurrogate(ch));
                }
            }
        }
        sl.draw(new Canvas(Bitmap.createBitmap(40, 60, Bitmap.Config.ARGB_8888)));
        assertEquals(Paint.Align.CENTER, tp.getTextAlign());
    }

    @Test
    void base64ViewGroupTextViewDialogUrlUtilEditTextAndMotionEvent() {
        byte[] raw = "hello world!".getBytes(StandardCharsets.UTF_8);
        String enc = Base64.encodeToString(raw, 2, 5, Base64.NO_WRAP | Base64.NO_PADDING);
        assertArrayEquals("llo w".getBytes(StandardCharsets.UTF_8), Base64.decode(enc, Base64.DEFAULT));
        assertArrayEquals(new byte[0], Base64.encode(new byte[0], Base64.DEFAULT));
        assertThrows(IllegalArgumentException.class, () -> Base64.decode("a", Base64.DEFAULT));

        ViewGroup vg = new ViewGroup(new Application());
        View child = new View(new Application());
        vg.addView(child);
        vg.addView(child);
        assertEquals(1, vg.getChildCount());
        assertNull(vg.getChildAt(5));

        TextView tv = new TextView(new Application());
        AtomicInteger fires = new AtomicInteger();
        tv.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) {}
            @Override public void afterTextChanged(Editable s) {
                fires.incrementAndGet();
                tv.removeTextChangedListener(this); // must not CME
                tv.setText("normalized"); // must not recurse infinitely
            }
        });
        tv.setText("raw");
        assertEquals(1, fires.get());
        assertEquals("normalized", tv.getText().toString());
        tv.append(null);
        assertEquals("normalized", tv.getText().toString());

        Dialog dlg = new Dialog(new Application());
        AtomicBoolean cancelled = new AtomicBoolean();
        AtomicBoolean dismissed = new AtomicBoolean();
        dlg.setOnCancelListener(d -> cancelled.set(true));
        dlg.setOnDismissListener(d -> dismissed.set(true));
        dlg.show();
        dlg.cancel();
        assertTrue(cancelled.get());
        assertTrue(dismissed.get());
        assertFalse(dlg.isShowing());

        assertEquals("downloadfile.jpg", URLUtil.guessFileName("https://example.com/..", null, "image/jpeg"));
        assertEquals("downloadfile.jpg", URLUtil.guessFileName("https://example.com", null, "image/jpeg"));
        assertEquals("downloadfile.png", URLUtil.guessFileName("https://example.com/CON.png", null, "image/png"));
        assertEquals("chapter_1.png", URLUtil.guessFileName("https://example.com/x", "attachment; filename=\"chapter:1.png\"", "image/png"));
        assertEquals("第1話.webp", URLUtil.guessFileName("https://example.com/x", "attachment; filename*=UTF-8''%E7%AC%AC1%E8%A9%B1.webp", null));
        assertEquals("quoted.png", URLUtil.guessFileName("https://example.com/x", "attachment; filename*=\"UTF-8''quoted.png\"", null));

        EditText et = new EditText(new Application());
        et.setText("hello");
        et.setSelection(-5, 999);
        assertEquals(0, et.getSelectionStart());
        assertEquals(5, et.getSelectionEnd());
        et.setSelection(-3);
        assertEquals(0, et.getSelectionStart());

        MotionEvent me = MotionEvent.obtain(0L, 0L, MotionEvent.ACTION_DOWN, 0, null, null, 0, 0, 1f, 1f, 0, 0, 0, 0);
        assertEquals(0f, me.getX());
        MotionEvent me2 = MotionEvent.obtain(0L, 0L, MotionEvent.ACTION_DOWN, 1, null, new MotionEvent.PointerCoords[] { null }, 0, 0, 1f, 1f, 0, 0, 0, 0);
        assertEquals(0f, me2.getY());
    }
}
