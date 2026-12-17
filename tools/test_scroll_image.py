import gc
import random
from pathlib import Path
import subprocess
import tempfile
import struct
import sys
import unittest
import weakref
import zlib
from unittest.mock import Mock, patch

import _scroll_decoder as codec
from scroll_image import (ImageDecoder, MAX_BMP_BYTES, _analyze, _bmp, _encoded_dimensions,
                          _grid, _possible_shifts, verify_vertical_motion, exact_rgb_region_digest)


def content(width=64, height=320):
    rng = random.Random(42)
    rows = [bytearray([240] * width) for _ in range(height)]
    # Nonperiodic, distributed text-like blocks with blank gutters.
    for y in range(4, height - 8, 11):
        for x in range(3, width - 6, 8):
            shade = rng.randrange(15, 170)
            for yy in range(y, y + rng.randrange(2, 6)):
                for xx in range(x, x + rng.randrange(3, 7)):
                    rows[yy][xx] = shade
    return [bytes(row) for row in rows]


def translated(rows, shift):
    return [rows[y - shift] if 0 <= y - shift < len(rows) else bytes([240] * len(rows[0]))
            for y in range(len(rows))]


def stripes(height):
    return [bytes(200 * ((x + bit) % 2) for x in range(64))
            for bit in random.Random(52).choices([0, 1], k=height)]


def png(rows):
    width, height = len(rows[0]), len(rows)
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack(
            '>I', zlib.crc32(kind + data) & 0xffffffff)
    raw = b''.join(b'\0' + bytes(v for pixel in row for v in (pixel,) * 3) for row in rows)
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b''))


def bmp(rows, bits=24, top_down=False):
    width, height = len(rows[0]), len(rows)
    stride = (width * bits // 8 + 3) // 4 * 4
    data = b''.join(b''.join(bytes([v, v, v] + ([255] if bits == 32 else [])) for v in row)
                    + bytes(stride - width * bits // 8)
                    for row in (rows if top_down else reversed(rows)))
    size = 54 + len(data)
    return (b'BM' + struct.pack('<IHHI', size, 0, 0, 54)
            + struct.pack('<IiiHHIIiiII', 40, width, -height if top_down else height,
                          1, bits, 0, len(data), 0, 0, 0, 0) + data)


class DecoderTests(unittest.TestCase):
    def worker(self, replies):
        decoder = ImageDecoder()
        decoder._channel, decoder._process = Mock(), Mock()
        if not callable(replies):
            chunks = iter(replies)

        def receive(buffer):
            chunk = replies(len(buffer)) if callable(replies) else next(chunks)
            self.assertLessEqual(len(chunk), len(buffer))
            buffer[:len(chunk)] = chunk
            return len(chunk)

        decoder._channel.recv_into.side_effect = receive
        self.addCleanup(decoder.close)
        return decoder

    def test_bounded_replies_reject_short_oversized_and_stale_frames(self):
        size = struct.pack('>I', 54)
        for parts in ([struct.pack('>I', MAX_BMP_BYTES + 1)], [struct.pack('>I', 53)],
                      [size[:2], b''], [size, bytes(53), b''], [size, bytes(54), b''],
                      [size, bytes(54), struct.pack('>I', 1)]):
            with self.subTest(lengths=list(map(len, parts))):
                decoder = self.worker(parts)
                with self.assertRaises(ValueError):
                    decoder.decode(b'frame')
                self.assertEqual(decoder._channel.recv_into.call_count, len(parts))
                decoder._channel.close.assert_called_once()
                with self.assertRaises(ValueError):
                    decoder.decode(b'next')
                self.assertEqual(decoder._channel.sendall.call_count, 2)

    def test_partial_replies_fill_exact_immutable_frames_without_read_ahead(self):
        size = struct.pack('>I', 55)
        replies = iter([size[:1], size[1:], b'a' * 15, b'b' * 40, bytes(4),
                        size, b'c' * 55, struct.pack('>I', 1)])
        requested = []

        def receive(limit):
            requested.append(limit)
            return next(replies)

        decoder = self.worker(receive)
        first = decoder.decode(b'one')
        second = decoder.decode(b'two')
        self.assertIsInstance(first, bytes)
        self.assertEqual(first, b'a' * 15 + b'b' * 40)
        self.assertEqual(second, b'c' * 55)
        self.assertEqual(requested, [4, 3, 55, 40, 4, 4, 55, 4])

    def test_another_thread_cannot_consume_the_outstanding_reply(self):
        from concurrent.futures import ThreadPoolExecutor
        replies = iter([struct.pack('>I', 54), bytes(54), bytes(4)])

        def receive(limit):
            if limit == 54:
                with self.assertRaisesRegex(ValueError, '^invalid_image_request$'):
                    pool.submit(decoder.decode, b'other').result(timeout=1)
            return next(replies)

        decoder = self.worker(receive)
        with ThreadPoolExecutor(max_workers=1) as pool:
            self.assertEqual(decoder.decode(b'owner'), bytes(54))
        self.assertEqual(decoder._channel.sendall.call_count, 2)
        self.assertEqual(decoder._number, 1)

    def test_each_image_gets_one_deadline_including_partial_reads(self):
        now = 0
        size = struct.pack('>I', 54)
        replies = iter([size, bytes(54), bytes(4), size, bytes(1), bytes(53), struct.pack('>I', 1)])

        def receive(limit):
            nonlocal now
            now += 1.5
            data = next(replies)
            self.assertLessEqual(len(data), limit)
            return data

        decoder = self.worker(receive)
        decoder._process.wait.side_effect = [subprocess.TimeoutExpired('worker', 0), None]
        with patch.object(codec, 'time') as clock:
            clock.monotonic.side_effect = lambda: now
            self.assertEqual(decoder.decode(b'one'), bytes(54))
            self.assertEqual(now, 4.5)
            # The next frame starts with a fresh six seconds, but even its
            # final sequence marker has to arrive before that same deadline.
            with self.assertRaises(TimeoutError):
                decoder.decode(b'two')
        self.assertEqual([call.args[0] for call in decoder._channel.settimeout.call_args_list],
                         [6, 6, 6, 4.5, 3, 6, 6, 6, 4.5, 3, 1.5])
        decoder._process.kill.assert_called_once_with()
        self.assertEqual(decoder._process.wait.call_count, 2)
        decoder.close()
        decoder._channel.close.assert_called_once()

    def test_worker_startup_counts_against_first_deadline(self):
        with ImageDecoder() as decoder, patch.object(codec, 'time') as clock:
            clock.monotonic.side_effect = [10, 16]
            with patch.object(codec.subprocess, 'Popen') as start:
                with self.assertRaises(TimeoutError):
                    decoder.decode(b'first')
                start.assert_called_once()
                self.assertEqual(start.call_args.args[0], [sys.executable, '-IBS', codec.__file__])
                self.assertTrue(start.call_args.kwargs['close_fds'])
                self.assertIs(start.call_args.kwargs['stdin'], start.call_args.kwargs['stdout'])
                self.assertEqual(start.call_args.kwargs['stderr'], subprocess.DEVNULL)
                self.assertEqual(decoder._channel.fileno(), -1)
                start.return_value.wait.assert_called_once_with(timeout=0)

    def test_reaping_is_bounded_even_if_channel_close_fails(self):
        decoder = self.worker([])
        decoder._channel.close.side_effect = OSError('private detail')
        decoder._process.wait.side_effect = subprocess.TimeoutExpired('worker', .5)
        with self.assertRaisesRegex(ValueError, '^decode_failed$'):
            decoder.close()
        decoder._process.kill.assert_called_once_with()
        self.assertEqual([call.kwargs for call in decoder._process.wait.call_args_list],
                         [{'timeout': .5}, {'timeout': .5}])

    def test_scope_exit_reaps_a_late_child_without_retrying_the_image(self):
        late = subprocess.TimeoutExpired('worker', .5)
        decoder = self.worker([b''])
        child = decoder._process
        child.returncode = None
        child.wait.side_effect = [late, late, -9]
        with decoder:
            with self.assertRaisesRegex(ValueError, '^decode_failed$'):
                decoder.decode(b'first')
            with self.assertRaisesRegex(ValueError, '^invalid_image_request$'):
                decoder.decode(b'next')
        child.returncode = -9
        decoder.close()
        child.kill.assert_called_once_with()
        decoder._channel.close.assert_called_once_with()
        self.assertEqual(decoder._channel.sendall.call_count, 2)
        self.assertEqual([call.kwargs for call in child.wait.call_args_list],
                         [{'timeout': 0}, {'timeout': .5}, {'timeout': .5}])

    def test_bad_bitmap_or_mismatched_dimensions_retire_a_shared_worker(self):
        image = png(content())
        for data in (bytes(54), bmp(content(height=100))):
            for method in ('motion', 'settle'):
                decoder = self.worker([struct.pack('>I', len(data)), data, bytes(4)])
                region = dict(viewport=(64, 320), roi=(0, 0, 64, 320), decoder=decoder)
                if method == 'motion':
                    result = verify_vertical_motion(image, image, direction='up', **region)
                    self.assertEqual(result.reason, 'decode_failed' if len(data) == 54
                                     else 'dimensions_changed')
                else:
                    with self.assertRaisesRegex(ValueError, '^invalid_region_image$'):
                        exact_rgb_region_digest(image, **region)
                decoder._process.wait.assert_called_once_with(timeout=0)
                with self.assertRaises(ValueError):
                    decoder.decode(image)

    @unittest.skipUnless(sys.platform == 'darwin', 'ImageIO is macOS only')
    def test_native_decoder_reuses_process_but_decodes_every_frame_and_reaps(self):
        rows = content()
        before, after = png(rows), png(translated(rows, -40))
        region = dict(viewport=(64, 320), roi=(0, 0, 64, 320))
        with ImageDecoder() as decoder:
            self.assertIsNone(decoder._process)
            reference = exact_rgb_region_digest(before, decoder=decoder, **region)
            child = decoder._process
            result = verify_vertical_motion(before, after, decoder=decoder, direction='up', **region)
            self.assertEqual(result.shift_y, -40)
            self.assertEqual(reference, exact_rgb_region_digest(before, decoder=decoder, **region))
            self.assertIs(decoder._process, child)
            self.assertEqual(decoder._number, 4)
        self.assertEqual(child.poll(), 0)
        with self.assertRaises(ValueError):
            decoder.decode(after)

    @unittest.skipUnless(sys.platform == 'darwin', 'ImageIO is macOS only')
    def test_native_truncated_second_frame_refuses_and_closes_session(self):
        data = png(content())
        with ImageDecoder() as decoder:
            result = verify_vertical_motion(data, data[:33], viewport=(64, 320),
                                            roi=(0, 0, 64, 320), direction='down', decoder=decoder)
            self.assertEqual(result.reason, 'decode_failed')
            self.assertIsNotNone(decoder._process.poll())
            self.assertEqual(decoder._number, 1)


class MotionTests(unittest.TestCase):
    def test_first_bitmap_is_released_before_decoding_the_second(self):
        rows = content(height=100)
        image = png(rows)
        decoded = []

        def convert(data, decoder):
            if decoded:
                gc.collect()
                self.assertEqual(sum(ref() is not None for ref in decoded), 0)
            bitmap = _bmp(bmp(rows))
            decoded.append(weakref.ref(bitmap))
            return bitmap

        with patch('scroll_image._convert_bitmap', convert):
            result = verify_vertical_motion(image, image, viewport=(64, 100),
                                            roi=(0, 0, 64, 100), direction='up')
        self.assertEqual(result.reason, 'insufficient_change')
        self.assertEqual(len(decoded), 2)

    def test_shift_filter_preserves_edge_union_and_inclusive_limits(self):
        # Only columns 1..5 of upper[1] and lower[2] overlap for this shift.
        # The edge at column 1 occurs in both frames and counts once.
        dark, light, all_edges = bytes(6), bytes([255] * 6), bytes([1] * 6)
        upper = [dark, bytes([0, 0, 18, 237, 255, 0]), light]
        lower = [light, light, bytes([255, 18, 0, 255, 237, 255])]
        ue = [all_edges, bytes([1, 1, 0, 1, 1, 0]), all_edges]
        le = [all_edges, all_edges, bytes([1, 1, 1, 0, 0, 1])]
        self.assertEqual(_possible_shifts(upper, lower, ue, le, [1], 5), [1])
        self.assertEqual(_possible_shifts(upper, lower, ue, le, [1], 6), [])
        lower[2] = bytes([255, 20, 0, 255, 237, 255])
        self.assertEqual(_possible_shifts(upper, lower, ue, le, [1], 5), [])

    def test_filtered_scores_match_exhaustive_search(self):
        before = content(height=120)
        repeated = before[:30] * 4
        for direction, sign in (('up', -1), ('down', 1)):
            for rows, shift in ((before, 15), (before, 60), (repeated, 20)):
                after = translated(rows, shift * sign)
                with self.subTest(direction=direction, shift=shift):
                    with patch('scroll_image._possible_shifts', return_value=range(15, 61)):
                        expected = _analyze(rows, after, 120, direction)
                    self.assertEqual(_analyze(rows, after, 120, direction), expected)

    def test_half_intensity_match_still_requires_full_precision(self):
        # Every column is an edge. Both errors halve to 9, but 13 misses
        # out of 63 columns put the exact match fraction below 80 percent.
        before = stripes(120)
        for error, reason in ((18, 'verified'), (19, 'no_coherent_translation')):
            after = translated(before, -30)
            after[:90] = [bytes(v + error if 1 <= x <= 13 else v for x, v in enumerate(row))
                          for row in after[:90]]
            self.assertEqual(_analyze(before, after, 120, 'up').reason, reason)

    def test_runner_up_at_match_limit_still_makes_motion_ambiguous(self):
        before = (stripes(30) * 5)[:121]
        for direction, shift in (('up', -20), ('down', 20)):
            after = translated(before, shift)
            # 19 of 100 rows miss at 20 pixels, 14 of 70 at 50 pixels.
            # The second alignment still qualifies at exactly 80 percent.
            for n in range(5, 96, 5):
                y = n if shift < 0 else len(before) - n
                after[y] = bytes(v + 20 for v in after[y])
            with self.subTest(direction=direction):
                self.assertEqual(_analyze(before, after, 121, direction).reason,
                                 'ambiguous_translation')

    def test_translation_both_directions_and_scaled_pixels(self):
        before = content()
        for shift, direction in ((-40, 'up'), (35, 'down')):
            with self.subTest(direction=direction):
                result = _analyze(before, translated(before, shift), 320, direction)
                self.assertTrue(result.verified, result)
                self.assertEqual(result.shift_y, shift)
                self.assertGreater(result.overlap, .5)
        result = _analyze(before, translated(before, -40), 640, 'up')
        self.assertTrue(result.verified, result)
        self.assertEqual(result.shift_y, -80)

    def test_native_pixel_translation_at_three_times_scale(self):
        before = content(width=192, height=975)
        for shift, direction in ((304, 'down'), (-304, 'up')):
            with self.subTest(shift=shift):
                images = [_bmp(bmp(rows))
                          for rows in (before, translated(before, shift))]
                grids = [_grid(image, (64, 325), (0, 0, 64, 325))
                         for image in images]
                result = _analyze(*grids, 325, direction)
                self.assertTrue(result.verified, result)
                self.assertAlmostEqual(result.shift_y, shift / 3)

    def test_scaled_raster_keeps_negative_motion_checks(self):
        before = content(width=192, height=975)
        rng = random.Random(19)
        unrelated = [bytes(rng.randrange(256) for _ in row) for row in before]
        cases = [(translated(before, 304), 'up'),
                 (unrelated, 'down'), (translated(before, 42), 'down'),
                 (translated(before, 603), 'down')]
        old = _grid(_bmp(bmp(before)), (64, 325), (0, 0, 64, 325))
        for after, direction in cases:
            with self.subTest(direction=direction, changed=after is unrelated):
                new = _grid(_bmp(bmp(after)), (64, 325), (0, 0, 64, 325))
                self.assertFalse(_analyze(old, new, 325, direction).verified)

    def test_identical_and_caret_blink_fail(self):
        before = content()
        caret = [bytearray(row) for row in before]
        for y in range(100, 125):
            caret[y][20] = 0
        for after in (before, [bytes(row) for row in caret]):
            self.assertFalse(_analyze(before, after, 320, 'up').verified)

    def test_sparse_changes_keep_the_whole_grid_denominator(self):
        before = [bytes(64) for _ in range(100)]
        after = [bytes(64) for _ in range(100)]
        for last, changed, reason in ((20, 63, 'insufficient_change'),
                                      (21, 64, 'no_coherent_translation')):
            after[45] = bytes([21] * 63 + [last])
            result = _analyze(before, after, 100, 'up')
            self.assertEqual(result.changed_fraction, changed / 6400)
            self.assertEqual(result.reason, reason)

    def test_noise_horizontal_and_wrong_direction_fail(self):
        before = content()
        rng = random.Random(11)
        noise = [bytes(rng.randrange(256) for _ in row) for row in before]
        horizontal = [bytes([240] * 10) + row[:-10] for row in before]
        for after, direction in ((noise, 'up'), (horizontal, 'up'),
                                 (translated(before, 40), 'up')):
            with self.subTest(direction=direction):
                self.assertFalse(_analyze(before, after, 320, direction).verified)

    def test_small_motion_large_motion_and_periodic_ambiguity_fail(self):
        before = content(height=600)
        for shift in (-5, -220):
            self.assertFalse(_analyze(before, translated(before, shift), 600, 'up').verified)
        repeated = content(height=80) * 4
        self.assertEqual(_analyze(repeated, translated(repeated, -40), 320, 'up').reason,
                         'ambiguous_translation')

    def test_one_narrow_moving_object_is_not_content_scroll(self):
        before = [bytes([240] * 64) for _ in range(320)]
        after = [bytearray(row) for row in before]
        for y in range(90, 240):
            for x in range(30, 33):
                after[y][x] = 0
        self.assertFalse(_analyze(before, [bytes(r) for r in after], 320, 'up').verified)

    def test_bmp_24_32_top_down_bottom_up_and_padding(self):
        rows = [bytes([0, 50, 200]), bytes([10, 40, 250])]
        for bits in (24, 32):
            for top_down in (False, True):
                image = _bmp(bmp(rows, bits, top_down))
                self.assertEqual([[image.gray(x, y) for x in range(3)] for y in range(2)],
                                 [list(row) for row in rows])

    def test_malformed_bmp_failures(self):
        valid = bmp(content(height=100))
        variants = [b'', valid[:-1], valid + b'\0']
        for offset, value in ((10, 30), (30, 3), (18, 0), (22, 0)):
            bad = bytearray(valid)
            struct.pack_into('<I', bad, offset, value)
            variants.append(bytes(bad))
        for data in variants:
            with self.assertRaises(ValueError):
                _bmp(data)

    def test_roi_excludes_stationary_chrome_and_maps_scaled_pixels(self):
        before = content(height=320)
        after = translated(before, -40)
        # Fixed bars outside the explicit ROI are deliberately not evidence.
        bars = [bytes([100] * 64) for _ in range(40)]
        old = _bmp(bmp(bars + before + bars))
        new = _bmp(bmp(bars + after + bars))
        grids = [_grid(image, (64, 400), (0, 40, 64, 320)) for image in (old, new)]
        self.assertTrue(_analyze(*grids, 320, 'up').verified)
        # Changes only outside the ROI cannot establish a scroll.
        changed_bars = [bytes([200] * 64) for _ in range(40)]
        new = _bmp(bmp(changed_bars + before + changed_bars))
        grids = [_grid(image, (64, 400), (0, 40, 64, 320)) for image in (old, new)]
        self.assertFalse(_analyze(*grids, 320, 'up').verified)
        with self.assertRaises(ValueError):
            _grid(old, (100, 400), (0, 40, 64, 320))

    def test_fractional_crop_samples_pixel_centers_at_the_row_cap(self):
        rows = [bytes((x + 7 * y) % 256 for x in range(256)) for y in range(1624)]
        image = _bmp(bmp(rows))
        grid = _grid(image, (128, 812), (.25, 4.25, 96, 801))
        # At 2x, 192 pixels give 64 columns spaced three pixels apart.
        # Sampling 1602 raster rows into 1600 skips an extra row halfway.
        self.assertEqual(grid, [rows[9 + r + r // 800][2:194:3] for r in range(1600)])

    def test_exact_region_uses_every_rgb_pixel_not_gray_or_sampling(self):
        rows = [bytes([100] * 128) for _ in range(240)]
        original = _bmp(bmp(rows))
        def changed(x, y):
            data = bytearray(original.data)
            # One red-channel level need not change rounded grayscale.
            at = original.offset + (original.height - 1 - y) * original.stride + x * 3 + 2
            data[at] += 1
            return _bmp(bytes(data))
        image = png(rows)
        def digest(bitmap):
            with patch('scroll_image._convert_bitmap', return_value=bitmap):
                return exact_rgb_region_digest(image, viewport=(128, 240), roi=(16, 30, 96, 150))
        reference = digest(original)
        self.assertEqual(reference, digest(changed(5, 5)))
        self.assertEqual(original.gray(81, 131), changed(81, 131).gray(81, 131))
        self.assertNotEqual(reference, digest(changed(81, 131)))
        rgba = _bmp(bmp(rows, bits=32, top_down=True))
        self.assertEqual(reference, digest(rgba))
        alpha = bytearray(rgba.data)
        alpha[rgba.offset + 131 * rgba.stride + 81 * 4 + 3] = 0
        self.assertEqual(reference, digest(_bmp(bytes(alpha))))
        for x, y in ((16, 30), (111, 179)):
            self.assertNotEqual(reference, digest(changed(x, y)))
        for x, y in ((15, 30), (112, 179), (16, 29), (111, 180)):
            self.assertEqual(reference, digest(changed(x, y)))

    def test_exact_region_invalid_geometry_or_decode_refuses(self):
        image = png(content())
        with patch('scroll_image._convert_bitmap') as convert:
            for roi in ((0, 0, 65, 320), (-1, 0, 64, 320)):
                with self.assertRaisesRegex(ValueError, 'invalid_region_image'):
                    exact_rgb_region_digest(image, viewport=(64, 320), roi=roi)
            convert.assert_not_called()
        with self.assertRaisesRegex(ValueError, 'invalid_region_image'):
            exact_rgb_region_digest(b'bad image', viewport=(64, 320), roi=(0, 0, 64, 320))
        with patch('scroll_image._convert_bitmap', side_effect=ValueError('private detail')):
            with self.assertRaisesRegex(ValueError, '^invalid_region_image$'):
                exact_rgb_region_digest(image, viewport=(64, 320), roi=(0, 0, 64, 320))

    @unittest.skipUnless(sys.platform == 'darwin', 'ImageIO is macOS only')
    def test_native_exact_region_ignores_only_pixels_outside_roi(self):
        rows = [bytes([100] * 128) for _ in range(240)]
        original = png(rows)
        outside = [bytearray(row) for row in rows]
        outside[5][5] += 1
        inside = [bytearray(row) for row in rows]
        inside[131][81] += 1
        kwargs = dict(viewport=(128, 240), roi=(16, 30, 96, 150))
        reference = exact_rgb_region_digest(original, **kwargs)
        self.assertEqual(reference, exact_rgb_region_digest(png(outside), **kwargs))
        self.assertNotEqual(reference, exact_rgb_region_digest(png(inside), **kwargs))

    def test_input_bounds_refuse_before_native_decoder(self):
        valid = png(content())
        cases = [dict(viewport=(64, 320), roi=(0, 0, 65, 320), direction='up'),
                 dict(viewport=(64, 320), roi=(0, -1, 64, 320), direction='up'),
                 dict(viewport=(64, 320), roi=(0, 0, 64, 320), direction='left'),
                 dict(viewport=(64, float('nan')), roi=(0, 0, 64, 320), direction='up')]
        with patch.object(codec.subprocess, 'Popen') as run:
            for args in cases:
                self.assertEqual(verify_vertical_motion(valid, valid, **args).reason, 'invalid_input')
            self.assertEqual(verify_vertical_motion(b'junk', valid, viewport=(64, 320),
                             roi=(0, 0, 64, 320), direction='up').reason, 'invalid_input')
            run.assert_not_called()

    def test_encoded_header_dimension_bound_and_jpeg(self):
        data = bytearray(png(content()))
        struct.pack_into('>I', data, 16, 100_000)
        with self.assertRaises(ValueError):
            _encoded_dimensions(bytes(data))
        jpeg = b'\xff\xd8\xff\xc0' + struct.pack('>HBHHB', 8, 8, 320, 64, 1)
        self.assertEqual(_encoded_dimensions(jpeg), (64, 320, 'jpg'))
        for data in (jpeg[:-2], b'\xff\xd8\xff\xe0\0\1', b'\x89PNG\r\n\x1a\n'):
            with self.assertRaises(ValueError):
                _encoded_dimensions(data)

    @unittest.skipUnless(sys.platform == 'darwin', 'ImageIO is macOS only')
    def test_native_png_conversion_and_translation(self):
        before = content()
        result = verify_vertical_motion(png(before), png(translated(before, -40)),
                                        viewport=(64, 320), roi=(0, 0, 64, 320), direction='up')
        self.assertTrue(result.verified, result)
        self.assertEqual(result.shift_y, -40)

    @unittest.skipUnless(sys.platform == 'darwin', 'native sips is macOS only')
    def test_native_jpeg_conversion_and_translation(self):
        before = content()
        with tempfile.TemporaryDirectory() as directory:
            encoded = []
            for index, rows in enumerate((before, translated(before, 35))):
                source = Path(directory) / f'{index}.png'
                target = Path(directory) / f'{index}.jpg'
                source.write_bytes(png(rows))
                subprocess.run(['/usr/bin/sips', '-s', 'format', 'jpeg', str(source),
                                '--out', str(target)], check=True, timeout=6,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                encoded.append(target.read_bytes())
            result = verify_vertical_motion(*encoded, viewport=(64, 320),
                                            roi=(0, 0, 64, 320), direction='down')
        self.assertTrue(result.verified, result)
        self.assertEqual(result.shift_y, 35)
        # EXIF orientation 6 rotates a non-square image by 90 degrees.
        # The resulting dimensions must still agree with the encoded header.
        exif = (b'Exif\0\0II*\0\x08\0\0\0\x01\0' + struct.pack('<HHII', 0x112, 3, 1, 6)
                + bytes(4))
        marker = b'\xff\xe1' + struct.pack('>H', len(exif) + 2) + exif
        rotated = encoded[0][:2] + marker + encoded[0][2:]
        result = verify_vertical_motion(rotated, encoded[1], viewport=(64, 320),
                                        roi=(0, 0, 64, 320), direction='down')
        self.assertEqual(result.reason, 'dimensions_changed')
        with self.assertRaisesRegex(ValueError, '^invalid_region_image$'):
            exact_rgb_region_digest(rotated, viewport=(64, 320), roi=(0, 0, 64, 320))

    def test_decode_failure_and_timeout_have_fixed_results_without_retry(self):
        rows = content()
        valid = png(rows)
        region = dict(viewport=(64, 320), roi=(0, 0, 64, 320))
        for error in (BrokenPipeError('private detail'), TimeoutError('private detail'),
                      ValueError('private detail')):
            for accepted in ([], [bmp(rows)]):
                decoder = Mock()
                decoder.decode.side_effect = accepted + [error]
                result = verify_vertical_motion(valid, valid, decoder=decoder, direction='up', **region)
                self.assertEqual(result.reason, 'decode_failed')
                self.assertFalse(result.verified)
                self.assertNotIn('private', repr(result))
                self.assertEqual(decoder.decode.call_count, len(accepted) + 1)
            decoder = Mock()
            decoder.decode.side_effect = error
            with self.assertRaisesRegex(ValueError, '^invalid_region_image$'):
                exact_rgb_region_digest(valid, decoder=decoder, **region)
            decoder.decode.assert_called_once_with(valid)


if __name__ == '__main__':
    unittest.main()
