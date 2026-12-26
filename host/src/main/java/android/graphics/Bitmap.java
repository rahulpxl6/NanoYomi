package android.graphics;

import java.awt.Color;
import java.awt.Graphics2D;
import java.awt.image.BufferedImage;
import java.awt.image.DataBufferInt;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.Buffer;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.IntBuffer;
import java.nio.ShortBuffer;
import javax.imageio.IIOImage;
import javax.imageio.ImageIO;
import javax.imageio.ImageWriteParam;
import javax.imageio.ImageWriter;

/** Pixels in a BufferedImage (ARGB_8888 or RGB_565), so extensions can unscramble pages: decode, redraw tiles, encode. */
public final class Bitmap {
    static { ImageIO.setUseCache(false); }
    private static final long MAX_BITMAP_BYTES = 256L * 1024L * 1024L;
    public enum Config { ALPHA_8, RGB_565, ARGB_4444, ARGB_8888, RGBA_F16, HARDWARE }
    public enum CompressFormat { JPEG, PNG, WEBP, WEBP_LOSSY, WEBP_LOSSLESS }

    volatile BufferedImage image;
    private final int width;
    private final int height;
    private final Config config;
    private volatile boolean recycled;

    Bitmap(BufferedImage image, Config config) {
        this.image = image;
        this.width = image.getWidth();
        this.height = image.getHeight();
        this.config = config == null ? Config.ARGB_8888 : config;
    }

    private static int bytesPerPixel(Config config) {
        if (config == null) return 4;
        return switch (config) {
            case ALPHA_8 -> 1;
            case RGB_565, ARGB_4444 -> 2;
            case RGBA_F16 -> 8;
            case ARGB_8888, HARDWARE -> 4;
        };
    }

    private static int allocatedBytesPerPixel(Config config) {
        return config == Config.RGB_565 ? 2 : 4;
    }

    private static int bufferedType(Config config) {
        return config == Config.RGB_565 ? BufferedImage.TYPE_USHORT_565_RGB : BufferedImage.TYPE_INT_ARGB;
    }

    private static void validateDimensions(int width, int height, Config config) {
        if (width <= 0 || height <= 0) {
            throw new IllegalArgumentException("width and height must be > 0 (" + width + "x" + height + ")");
        }
        int effectiveBpp = Math.max(bytesPerPixel(config), allocatedBytesPerPixel(config));
        long maxPixels = Math.min(MAX_BITMAP_BYTES, Integer.MAX_VALUE) / effectiveBpp;
        // Divide instead of multiplying to avoid signed 64-bit overflow on huge width/height.
        if (width > maxPixels / height) {
            throw new IllegalArgumentException("Bitmap dimensions too large: " + width + "x" + height + " (" + config + ")");
        }
    }

    /** Any decoded image as ARGB_8888 (or real 16-bit RGB_565 when requested). */
    static Bitmap of(BufferedImage src) { return of(src, Config.ARGB_8888); }

    static Bitmap of(BufferedImage src, Config preferred) {
        if (src == null) return null;
        Config target = preferred == Config.RGB_565 ? Config.RGB_565 : Config.ARGB_8888;
        validateDimensions(src.getWidth(), src.getHeight(), target);
        int type = bufferedType(target);
        if (src.getType() == type) return new Bitmap(src, target);
        BufferedImage converted = new BufferedImage(src.getWidth(), src.getHeight(), type);
        Graphics2D g = converted.createGraphics();
        try {
            g.drawImage(src, 0, 0, null);
        } finally {
            g.dispose();
        }
        return new Bitmap(converted, target);
    }

    public static Bitmap createBitmap(int width, int height, Config config) {
        Config effective = config == null ? Config.ARGB_8888 : config;
        validateDimensions(width, height, effective);
        return new Bitmap(new BufferedImage(width, height, bufferedType(effective)), effective);
    }

    public static Bitmap createBitmap(Bitmap source, int x, int y, int width, int height) {
        if (source == null) throw new NullPointerException("source bitmap is null");
        BufferedImage srcImg = source.requireImage();
        if (x < 0 || y < 0 || width <= 0 || height <= 0) {
            throw new IllegalArgumentException("invalid crop region");
        }
        if ((long) x + width > source.width || (long) y + height > source.height) {
            throw new IllegalArgumentException("crop region exceeds source bitmap bounds");
        }
        Bitmap out = createBitmap(width, height, source.config);
        Graphics2D g = out.image.createGraphics();
        try {
            g.drawImage(srcImg, 0, 0, width, height, x, y, x + width, y + height, null);
        } finally {
            g.dispose();
        }
        return out;
    }

    public static Bitmap createBitmap(Bitmap source) {
        if (source == null) throw new NullPointerException("source bitmap is null");
        return createBitmap(source, 0, 0, source.width, source.height);
    }

    public static Bitmap createBitmap(int[] colors, int width, int height, Config config) {
        if (colors == null) throw new NullPointerException("colors array is null");
        Config effective = config == null ? Config.ARGB_8888 : config;
        validateDimensions(width, height, effective);
        if ((long) width * (long) height > colors.length) {
            throw new IllegalArgumentException("colors array shorter than width * height");
        }
        Bitmap out = createBitmap(width, height, effective);
        out.image.setRGB(0, 0, width, height, colors, 0, width);
        return out;
    }

    public static Bitmap createScaledBitmap(Bitmap src, int width, int height, boolean filter) {
        if (src == null) throw new NullPointerException("source bitmap is null");
        BufferedImage srcImg = src.requireImage();
        Bitmap out = createBitmap(width, height, src.config);
        Graphics2D g = out.image.createGraphics();
        try {
            if (filter) g.setRenderingHint(java.awt.RenderingHints.KEY_INTERPOLATION, java.awt.RenderingHints.VALUE_INTERPOLATION_BILINEAR);
            g.drawImage(srcImg, 0, 0, width, height, null);
        } finally {
            g.dispose();
        }
        return out;
    }

    BufferedImage requireImage() {
        BufferedImage img = image;
        if (recycled || img == null) throw new IllegalStateException("Bitmap is recycled");
        return img;
    }

    void checkNotRecycled() {
        requireImage();
    }

    public int getWidth() { return width; }
    public int getHeight() { return height; }
    public Config getConfig() { return config; }
    public boolean isMutable() { return !recycled; }
    public boolean isRecycled() { return recycled; }
    public boolean hasAlpha() { return config != Config.RGB_565; }
    public int getRowBytes() { return Math.multiplyExact(width, bytesPerPixel(config)); }
    public int getByteCount() { return Math.multiplyExact(getRowBytes(), height); }
    public int getAllocationByteCount() { return getByteCount(); }

    public synchronized void recycle() {
        if (recycled) return;
        recycled = true;
        if (image != null) {
            image.flush();
            image = null;
        }
    }

    public Bitmap copy(Config config, boolean isMutable) {
        BufferedImage img = requireImage();
        Config target = config == null ? this.config : config;
        Bitmap out = createBitmap(width, height, target);
        Graphics2D g = out.image.createGraphics();
        try {
            g.drawImage(img, 0, 0, null);
        } finally {
            g.dispose();
        }
        return out;
    }

    public int getPixel(int x, int y) {
        return requireImage().getRGB(x, y);
    }

    public void setPixel(int x, int y, int color) {
        requireImage().setRGB(x, y, color);
    }

    public void eraseColor(int color) {
        BufferedImage img = requireImage();
        Graphics2D g = img.createGraphics();
        try {
            g.setComposite(java.awt.AlphaComposite.Src);
            g.setColor(new Color(color, hasAlpha()));
            g.fillRect(0, 0, width, height);
        } finally {
            g.dispose();
        }
    }

    public void getPixels(int[] pixels, int offset, int stride, int x, int y, int width, int height) {
        requireImage().getRGB(x, y, width, height, pixels, offset, stride);
    }

    public void setPixels(int[] pixels, int offset, int stride, int x, int y, int width, int height) {
        requireImage().setRGB(x, y, width, height, pixels, offset, stride);
    }

    private int[] directPixels(BufferedImage img) {
        return img != null && img.getType() == BufferedImage.TYPE_INT_ARGB && img.getRaster().getDataBuffer() instanceof DataBufferInt db
            ? db.getData()
            : null;
    }

    /** ARGB_8888 in memory is R, G, B, A bytes; RGB_565 is 16-bit 5-6-5 shorts, as on Android. */
    public void copyPixelsFromBuffer(Buffer src) {
        BufferedImage img = requireImage();
        if (src == null) throw new NullPointerException("src buffer is null");
        int w = width, h = height, n = Math.multiplyExact(w, h);
        if (config == Config.RGB_565) {
            int[] px = new int[n];
            if (src instanceof ShortBuffer sb) {
                if (sb.remaining() < n) throw new RuntimeException("Buffer not large enough for pixels");
                for (int i = 0; i < n; i++) px[i] = rgb565ToArgb(sb.get() & 0xffff);
            } else if (src instanceof ByteBuffer b) {
                if (b.remaining() < n * 2) throw new RuntimeException("Buffer not large enough for pixels");
                for (int i = 0; i < n; i++) px[i] = rgb565ToArgb(b.getShort() & 0xffff);
            } else {
                throw new IllegalArgumentException("Unsupported buffer type for RGB_565: " + src.getClass().getName());
            }
            img.setRGB(0, 0, w, h, px, 0, w);
            return;
        }
        int[] direct = directPixels(img);
        int[] px = direct != null ? direct : new int[n];
        if (src instanceof ByteBuffer b) {
            if (b.remaining() < n * 4) throw new RuntimeException("Buffer not large enough for pixels");
            for (int i = 0; i < n; i++) {
                int r = b.get() & 0xff, g = b.get() & 0xff, bl = b.get() & 0xff, a = b.get() & 0xff;
                px[i] = a << 24 | r << 16 | g << 8 | bl;
            }
        } else if (src instanceof IntBuffer b) {
            if (b.remaining() < n) throw new RuntimeException("Buffer not large enough for pixels");
            boolean little = b.order() == ByteOrder.LITTLE_ENDIAN;
            for (int i = 0; i < n; i++) {
                int v = b.get();
                px[i] = little
                    // LE bytes [R, G, B, A] read as 0xAABBGGRR -> 0xAARRGGBB.
                    ? (v & 0xff00ff00) | ((v & 0xff) << 16) | ((v >>> 16) & 0xff)
                    // BE bytes [R, G, B, A] read as 0xRRGGBBAA -> 0xAARRGGBB.
                    : (v >>> 8) | (v << 24);
            }
        } else {
            throw new IllegalArgumentException("Unsupported buffer type: " + src.getClass().getName());
        }
        if (direct == null) img.setRGB(0, 0, w, h, px, 0, w);
    }

    public void copyPixelsToBuffer(Buffer dst) {
        BufferedImage img = requireImage();
        if (dst == null) throw new NullPointerException("dst buffer is null");
        int w = width, h = height, n = Math.multiplyExact(w, h);
        int[] px = directPixels(img);
        if (px == null) px = img.getRGB(0, 0, w, h, null, 0, w);
        if (config == Config.RGB_565) {
            if (dst instanceof ShortBuffer sb) {
                if (sb.remaining() < n) throw new RuntimeException("Buffer not large enough for pixels");
                for (int i = 0; i < n; i++) sb.put((short) argbToRgb565(px[i]));
            } else if (dst instanceof ByteBuffer b) {
                if (b.remaining() < n * 2) throw new RuntimeException("Buffer not large enough for pixels");
                for (int i = 0; i < n; i++) b.putShort((short) argbToRgb565(px[i]));
            } else {
                throw new IllegalArgumentException("Unsupported buffer type for RGB_565: " + dst.getClass().getName());
            }
            return;
        }
        if (dst instanceof ByteBuffer b) {
            if (b.remaining() < n * 4) throw new RuntimeException("Buffer not large enough for pixels");
            for (int i = 0; i < n; i++) {
                int v = px[i];
                b.put((byte) (v >> 16)).put((byte) (v >> 8)).put((byte) v).put((byte) (v >>> 24));
            }
        } else if (dst instanceof IntBuffer b) {
            if (b.remaining() < n) throw new RuntimeException("Buffer not large enough for pixels");
            boolean little = b.order() == ByteOrder.LITTLE_ENDIAN;
            for (int i = 0; i < n; i++) {
                int v = px[i];
                b.put(little
                    ? (v & 0xff00ff00) | ((v & 0xff) << 16) | ((v >>> 16) & 0xff)
                    : (v << 8) | (v >>> 24));
            }
        } else {
            throw new IllegalArgumentException("Unsupported buffer type: " + dst.getClass().getName());
        }
    }

    private static int rgb565ToArgb(int p) {
        int r = (p >>> 11) & 0x1f;
        int g = (p >>> 5) & 0x3f;
        int b = p & 0x1f;
        return 0xff000000 | ((r << 3 | r >>> 2) << 16) | ((g << 2 | g >>> 4) << 8) | (b << 3 | b >>> 2);
    }

    private static int argbToRgb565(int argb) {
        int r = (argb >>> 19) & 0x1f;
        int g = (argb >>> 10) & 0x3f;
        int b = (argb >>> 3) & 0x1f;
        return (r << 11) | (g << 5) | b;
    }

    /** JPEG honours quality. TwelveMonkeys WebP is decode-only, so WebP requests encode as PNG, which KuroYomi reads seamlessly. */
    public boolean compress(CompressFormat format, int quality, OutputStream stream) {
        BufferedImage img = requireImage();
        if (format == null || stream == null) return false;
        try {
            if (format == CompressFormat.JPEG) {
                var writers = ImageIO.getImageWritersByFormatName("jpeg");
                if (!writers.hasNext()) return false;
                BufferedImage rgb = new BufferedImage(width, height, BufferedImage.TYPE_INT_RGB);
                Graphics2D g = rgb.createGraphics();
                try {
                    g.setColor(Color.WHITE);
                    g.fillRect(0, 0, width, height);
                    g.drawImage(img, 0, 0, null);
                } finally {
                    g.dispose();
                }
                ImageWriter writer = writers.next();
                ImageWriteParam param = writer.getDefaultWriteParam();
                param.setCompressionMode(ImageWriteParam.MODE_EXPLICIT);
                param.setCompressionQuality(Math.max(0, Math.min(100, quality)) / 100f);
                try (var out = ImageIO.createImageOutputStream(stream)) {
                    if (out == null) return false;
                    writer.setOutput(out);
                    writer.write(null, new IIOImage(rgb, null, null), param);
                } finally {
                    writer.dispose();
                }
                return true;
            }
            // ImageIO on JDK has no WebP encoder; PNG preserves exact pixels and alpha.
            return ImageIO.write(img, "png", stream);
        } catch (IOException e) {
            return false;
        }
    }
}
