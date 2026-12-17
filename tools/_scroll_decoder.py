"""Private, bounded macOS ImageIO worker for the scroll verifier."""

import io
import struct
import sys

if __name__ != "__main__":
    # Only the parent owns the socket, deadline and child lifetime. Keep
    # process management off the worker's first-frame startup path.
    import socket
    import subprocess
    import threading
    import time


MAX_ENCODED_BYTES = 16 * 1024 * 1024
MAX_PIXELS = 12_000_000
MAX_DIMENSION = 8192
_BMP_OVERHEAD = 4096
MAX_BMP_BYTES = MAX_PIXELS * 4 + _BMP_OVERHEAD
_TIMEOUT = 6
_WORD = struct.Struct(">I")


def dimensions(width, height):
    if not (0 < width <= MAX_DIMENSION and 0 < height <= MAX_DIMENSION
            and width * height <= MAX_PIXELS):
        raise ValueError("dimensions")
    return width, height


def _remaining(deadline):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("decode_failed")
    return remaining


class _Reply(io.RawIOBase):
    """Fill the caller's buffer directly, with one deadline across all reads."""

    def __init__(self, channel, deadline):
        self.channel, self.deadline = channel, deadline

    def readable(self):
        return True

    def readinto(self, buffer):
        self.channel.settimeout(_remaining(self.deadline))
        return self.channel.recv_into(buffer)


def _read(reply, size):
    data = reply.read(size)
    if len(data) != size:
        raise ValueError("short_image_reply")
    return data


class ImageDecoder:
    """One sequential owner. A failed frame ends the session without a retry."""

    def __init__(self):
        self._process = self._channel = None
        self._number = 0
        self._closed = False
        self._owner = threading.current_thread()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def _start(self):
        self._channel, peer = socket.socketpair()
        with peer:
            try:
                self._process = subprocess.Popen(
                    [sys.executable, "-IBS", __file__], stdin=peer, stdout=peer,
                    stderr=subprocess.DEVNULL, close_fds=True)
            except subprocess.SubprocessError:
                raise ValueError("decode_failed") from None

    def decode(self, image):
        if (self._closed or threading.current_thread() is not self._owner
                or not isinstance(image, bytes) or not 0 < len(image) <= MAX_ENCODED_BYTES):
            raise ValueError("invalid_image_request")
        deadline = time.monotonic() + _TIMEOUT
        try:
            if self._process is None:
                self._start()
            channel = self._channel
            channel.settimeout(_remaining(deadline))
            channel.sendall(_WORD.pack(len(image)))
            channel.settimeout(_remaining(deadline))
            channel.sendall(image)
            # A one-byte buffer makes every field an exact multiple of the
            # buffer size. Read into the result without rounding up or reading
            # ahead into a payload whose length has not yet been checked.
            with io.BufferedReader(_Reply(channel, deadline), buffer_size=1) as reply:
                size, = _WORD.unpack(_read(reply, _WORD.size))
                if not 54 <= size <= MAX_BMP_BYTES:
                    raise ValueError("bmp_size")
                data = _read(reply, size)
                # Accept only a complete response to this frame, in order.
                number, = _WORD.unpack(_read(reply, _WORD.size))
            _remaining(deadline)
            if number != self._number:
                raise ValueError("image_sequence")
            self._number += 1
            return data
        except BaseException:
            self.close(abort=True)
            raise

    def close(self, *, abort=False):
        if self._closed:
            # A frame can fail while the killed child is still exiting.
            # Reap it at scope exit without reopening the channel or resending.
            if self._process is not None and self._process.returncode is None:
                self._wait_for_exit()
            return
        self._closed = True
        try:
            if self._channel is not None:
                self._channel.close()
        finally:
            if self._process is not None:
                self._reap(abort)

    def _reap(self, abort):
        try:
            self._process.wait(timeout=0 if abort else .5)
        except subprocess.TimeoutExpired:
            self._process.kill()
            self._wait_for_exit()

    def _wait_for_exit(self):
        try:
            self._process.wait(timeout=.5)
        except subprocess.TimeoutExpired:
            raise ValueError("decode_failed") from None


def _image_io():
    """Load the system frameworks only in the isolated child."""
    from contextlib import ExitStack
    from ctypes import (CDLL, byref, c_bool, c_char_p, c_int, c_long, c_size_t,
                        c_ubyte, c_uint32, c_void_p)

    cf = CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
    cg = CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    image_io = CDLL("/System/Library/Frameworks/ImageIO.framework/ImageIO")
    ref = c_void_p
    utf8 = 0x08000100  # kCFStringEncodingUTF8

    def bind(library, name, result, *args):
        fn = getattr(library, name)
        fn.argtypes, fn.restype = args, result
        return fn

    release = bind(cf, "CFRelease", None, ref)
    make_data = bind(cf, "CFDataCreate", ref, ref, c_char_p, c_long)
    make_buffer = bind(cf, "CFDataCreateMutable", ref, ref, c_long)
    length = bind(cf, "CFDataGetLength", c_long, ref)
    pointer = bind(cf, "CFDataGetBytePtr", ref, ref)
    make_string = bind(cf, "CFStringCreateWithCString", ref, ref, c_char_p, c_uint32)
    equal = bind(cf, "CFEqual", c_bool, ref, ref)
    dictionary = bind(cf, "CFDictionaryCreate", ref, ref, ref, ref, c_long, ref, ref)
    lookup = bind(cf, "CFDictionaryGetValue", ref, ref, ref)
    type_id = bind(cf, "CFGetTypeID", c_size_t, ref)
    number_type = bind(cf, "CFNumberGetTypeID", c_size_t)()
    number = bind(cf, "CFNumberGetValue", c_bool, ref, c_int, ref)
    make_source = bind(image_io, "CGImageSourceCreateWithData", ref, ref, ref)
    source_type = bind(image_io, "CGImageSourceGetType", ref, ref)
    properties = bind(image_io, "CGImageSourceCopyPropertiesAtIndex", ref, ref, c_size_t, ref)
    image = bind(image_io, "CGImageSourceCreateImageAtIndex", ref, ref, c_size_t, ref)
    transformed = bind(image_io, "CGImageSourceCreateThumbnailAtIndex", ref, ref, c_size_t, ref)
    status = bind(image_io, "CGImageSourceGetStatusAtIndex", c_int, ref, c_size_t)
    width = bind(cg, "CGImageGetWidth", c_size_t, ref)
    height = bind(cg, "CGImageGetHeight", c_size_t, ref)
    destination = bind(image_io, "CGImageDestinationCreateWithData", ref, ref, ref, c_size_t, ref)
    add = bind(image_io, "CGImageDestinationAddImage", None, ref, ref, ref)
    finalize = bind(image_io, "CGImageDestinationFinalize", c_bool, ref)
    pixel_width = ref.in_dll(image_io, "kCGImagePropertyPixelWidth")
    pixel_height = ref.in_dll(image_io, "kCGImagePropertyPixelHeight")
    orientation = ref.in_dll(image_io, "kCGImagePropertyOrientation")
    keys = (ref * 2)(ref.in_dll(image_io, "kCGImageSourceCreateThumbnailFromImageAlways"),
                     ref.in_dll(image_io, "kCGImageSourceCreateThumbnailWithTransform"))
    yes = ref.in_dll(cf, "kCFBooleanTrue")
    values = (ref * 2)(yes, yes)

    def integer(info, key, default=0):
        value = lookup(info, key)
        if not value:
            return default
        result = c_int()
        # kCFNumberSInt32Type
        if type_id(value) != number_type or not number(value, 3, byref(result)):
            raise ValueError("image_property")
        return result.value

    def convert(data, target):
        with ExitStack() as frame:
            def own(obj):
                if not obj:
                    raise ValueError("decode_failed")
                frame.callback(release, obj)
                return obj

            png = data.startswith(b"\x89PNG\r\n\x1a\n")
            if not png and not data.startswith(b"\xff\xd8"):
                raise ValueError("format")
            encoded = own(make_data(None, data, len(data)))
            source = own(make_source(encoded, None))
            expected = own(make_string(None, b"public.png" if png else b"public.jpeg", utf8))
            kind = source_type(source)
            if not kind or not equal(kind, expected):
                raise ValueError("format")
            info = own(properties(source, 0, None))
            dimensions(integer(info, pixel_width), integer(info, pixel_height))
            if 2 <= integer(info, orientation, 1) <= 8:
                # Match sips EXIF orientation. Always use the full original
                # with no scaling limit, never a stored preview.
                options = own(dictionary(None, keys, values, 2, None, None))
                raster = own(transformed(source, 0, options))
            else:
                raster = own(image(source, 0, None))
            w, h = dimensions(width(raster), height(raster))
            # A 32-bit row includes any padding required by a 24-bit row.
            capacity = w * h * 4 + _BMP_OVERHEAD
            buffer = own(make_buffer(None, capacity))
            bmp = own(make_string(None, b"com.microsoft.bmp", utf8))
            output = own(destination(buffer, bmp, 1, None))
            add(output, raster, None)
            # ImageIO may emit a BMP for an incomplete PNG that sips refuses.
            if not finalize(output) or (png and status(source, 0) != 0):
                raise ValueError("decode_failed")
            size = length(buffer)
            pixels = pointer(buffer)
            if not 54 <= size <= capacity or not pixels:
                raise ValueError("bmp_size")
            # Write the buffer while the owning CFData is alive. Avoid a
            # second full raster in the worker.
            target.write(_WORD.pack(size))
            target.write((c_ubyte * size).from_address(pixels))

    return convert


def _serve():
    convert = _image_io()
    source, target = sys.stdin.buffer, sys.stdout.buffer
    number = 0
    while True:
        header = source.read(_WORD.size)
        if not header:
            return
        size, = _WORD.unpack(header)
        if not 0 < size <= MAX_ENCODED_BYTES:
            raise ValueError("encoded_size")
        data = source.read(size)
        if len(data) != size:
            raise ValueError("short_image")
        convert(data, target)
        del data
        target.write(_WORD.pack(number))
        target.flush()
        number += 1


if __name__ == "__main__":
    _serve()
