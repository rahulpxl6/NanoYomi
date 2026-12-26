package ca.mpreg.imagedecoder;

import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import java.io.InputStream;
import java.nio.ByteBuffer;

/** One frame per image, as RGBA bytes, decoded with BitmapFactory. Never HDR. */
public final class ImageDecoder implements AutoCloseable {
    public static final Companion Companion = new Companion();
    private volatile Bitmap image;

    private ImageDecoder(Bitmap image) { this.image = image; }

    public boolean isHdr() { return false; }

    /** The image once, then null. */
    public Frame decodeNext() {
        final Bitmap b;
        synchronized (this) {
            if (image == null || image.isRecycled()) {
                image = null;
                return null;
            }
            b = image;
            image = null;
        }
        try {
            long bytes = (long) b.getWidth() * (long) b.getHeight() * 4L;
            if (bytes <= 0L || bytes > Integer.MAX_VALUE) {
                throw new IllegalStateException("Decoded frame too large: " + b.getWidth() + "x" + b.getHeight());
            }
            ByteBuffer pixels = ByteBuffer.allocate((int) bytes);
            b.copyPixelsToBuffer(pixels);
            pixels.flip();
            return new Frame(b.getWidth(), b.getHeight(), pixels);
        } finally {
            b.recycle();
        }
    }

    @Override public void close() {
        final Bitmap b;
        synchronized (this) {
            b = image;
            image = null;
        }
        if (b != null) {
            b.recycle();
        }
    }

    public static final class Frame {
        private final int width, height;
        private final ByteBuffer image;
        Frame(int width, int height, ByteBuffer image) { this.width = width; this.height = height; this.image = image; }
        public int getWidth() { return width; }
        public int getHeight() { return height; }
        public ByteBuffer getImage() { return image; }
    }

    public static final class Companion {
        private Companion() {}

        public ImageDecoder open(InputStream stream, boolean cropBorders) {
            if (stream == null) return null;
            Bitmap b = BitmapFactory.decodeStream(stream);
            return b == null ? null : new ImageDecoder(b);
        }

        public static ImageDecoder open$default(Companion c, InputStream stream, boolean cropBorders, int mask, Object unused) {
            if (c == null) return null;
            if ((mask & 2) != 0) cropBorders = false;
            return c.open(stream, cropBorders);
        }
    }
}
