#!/usr/bin/env python3
"""Boot Bazzulto in QEMU without a display and run the regression suite.

Usage: run_qemu.py <qemu command line...>      (normally via `make test`)
Set CASE_PREFIX to run only the cases whose name starts with it.

Commands are typed into the guest through the QEMU monitor (`sendkey`), and
results are read from the serial log, where the kernel mirrors every write to
fd 1 / fd 2 as `[stdout] ...` / `[stderr] ...` lines.
"""
import os
import re
import socket
import string
import subprocess
import sys
import tempfile
import time

BOOT_TIMEOUT = 120
COMMAND_TIMEOUT = 60
MARKER = "E-N-D"
STEP_MARKER = "S-T-E-P"
# bzdisplayd's text grid: top margin and line height in pixels
# (userspace/system/bzdisplayd/src/main.rs, text_renderer.rs).
TEXT_TOP = 8
LINE_HEIGHT = 16
TEXT_LEFT = 8
CELL_WIDTH = 8

# (name, command, expected exit status, substrings expected on stdout, options)
# options: "yes" / "no" / "always" answer the Binary Permission Model prompt,
#          "interrupt" presses Ctrl-C while the command runs,
#          "suspend" presses Ctrl-Z instead, "end-of-file" Ctrl-D;
#          with a key, a second line in the command is typed after the key,
#          "keys:..." types keys while the command runs instead: <name> is a
#              QEMU key name (<ret>, <ctrl-s>, <pgdn>), other characters are typed;
#              with several key options (a control key counts as the first),
#              line n of the command is typed, then key option n; the lines
#              after the last key option come with the end marker. Line n+1
#              is typed only after line n has finished (a step marker), so
#              keys always reach the program, never the shell. Passwords for
#              su and passwd are typed this way: both read /dev/tty, never
#              stdin. Keys typed before a program reads them wait in the
#              terminal's line buffer, so one option may answer several
#              prompts of the same line,
#          "screen-kept" compares the first text row of the screen (a QEMU
#              screendump) 1.5 s after the command is typed with the same row
#              at the end; the command must sleep 4 s before its keys are due,
#          "reboot" types the first line, waits for the machine to boot
#              again and then types the second line,
#          "known-failure" reports the case without failing the run.

# ---------------------------------------------------------------------------
# Screen cases: bzdisplayd's colors and scrollback, checked on screendumps.
# Each takes the guest and returns an error text or None.
# ---------------------------------------------------------------------------

# Palette colors (userspace/system/bzdisplayd/src/sgr.rs PALETTE).
RED, GREEN, BRIGHT_BLUE, BRIGHT_YELLOW = (205, 0, 0), (0, 205, 0), (92, 92, 255), (255, 255, 0)


def pixels_of(screen):
    width, height, data = screen
    return [tuple(data[i:i + 3]) for i in range(0, width * height * 3, 3)]


def has_color(screen, color):
    return color in set(pixels_of(screen))


def is_reddish(pixel):
    """A glyph pixel of red text: red blended over black keeps g = b = 0."""
    r, g, b = pixel
    return r >= 60 and g == 0 and b == 0


def is_greenish(pixel):
    r, g, b = pixel
    return g >= 60 and r == 0 and b == 0


def is_bluish(pixel):
    r, g, b = pixel
    return b >= 60 and r == 0 and g == 0


def row_kinds(screen, tests):
    """For each text row, the names of the `tests` (name -> predicate) that
    some pixel of the row passes."""
    width, height, data = screen
    kinds = []
    for top in range(TEXT_TOP, height - LINE_HEIGHT + 1, LINE_HEIGHT):
        band = (tuple(data[i:i + 3]) for i in range(top * width * 3, (top + LINE_HEIGHT) * width * 3, 3))
        found = set()
        for pixel in band:
            for name, test in tests.items():
                if name not in found and test(pixel):
                    found.add(name)
        kinds.append(found)
    return kinds


def top_half(screen):
    """The upper half of the screen: far from the prompt's blinking cursor."""
    width, height, data = screen
    return data[:(height // 2) * width * 3]


# Prints a line on a red background, then exactly one screen of lines:
# after the end marker and the prompt, the red line is just above the
# live screen, inside the first page of scrollback.
SCROLLBACK_SETUP = "clear; r=$(stty size | cut -d' ' -f1); printf '\\033[41mtop\\033[m\\n'; seq $r"


def settled_screen(guest, done, timeout=8):
    """A screendump once `done(screen)` holds, or the last one after
    `timeout` seconds. The end marker reaches the serial log when it is
    written, before bzdisplayd has drawn it (and the bold face is loaded
    the first time bold text is drawn)."""
    deadline = time.time() + timeout
    while True:
        screen = guest.screendump()
        if screen is not None and (done(screen) or time.time() > deadline):
            return screen
        if screen is None and time.time() > deadline:
            return None


def press_and_wait(guest, key):
    """Press a key and give bzdisplayd time to repaint (it polls every
    50 ms; a full repaint draws every cell)."""
    guest.press(key)
    time.sleep(1)


def check_scrollback(guest):
    error = run_case(guest, SCROLLBACK_SETUP, 0, [], ())
    if error:
        return error
    time.sleep(1)
    live = guest.screendump()
    if live is None or has_color(live, RED):
        return "the red line is still on the live screen"
    press_and_wait(guest, "shift-pgup")
    back = guest.screendump()
    if back is None or not has_color(back, RED):
        return "Shift-PgUp did not show the earlier lines"
    press_and_wait(guest, "shift-pgdn")
    if has_color(guest.screendump(), RED):
        return "Shift-PgDn did not show the later lines"
    press_and_wait(guest, "shift-pgup")
    if not has_color(guest.screendump(), RED):
        return "the second Shift-PgUp did not show the earlier lines"
    # Any other key goes back to the bottom; Backspace at an empty prompt
    # changes nothing else.
    press_and_wait(guest, "backspace")
    after = guest.screendump()
    if after is None or top_half(after) != top_half(live):
        return "a key did not bring back the live screen"
    return None


def check_scrollback_off_in_alternate_screen(guest):
    error = run_case(guest, SCROLLBACK_SETUP, 0, [], ())
    if error:
        return error
    guest.mark()
    guest.type(f"tput smcup; echo on-the-alternate-screen; sleep 5; tput rmcup; echo {MARKER} $?")
    if not guest.wait_for("on-the-alternate-screen", COMMAND_TIMEOUT):
        return "no output on the alternate screen"
    press_and_wait(guest, "shift-pgup")
    if has_color(guest.screendump(), RED):
        return "Shift-PgUp showed the scrollback on the alternate screen"
    if not guest.wait_for(MARKER + r" (\d+)", COMMAND_TIMEOUT):
        return "timeout"
    # The prompt comes after the marker, and new output brings the view
    # back to the live screen: let it be drawn before paging up (as
    # check_scrollback does).
    time.sleep(1)
    # Back on the main screen, its history is still there.
    press_and_wait(guest, "shift-pgup")
    found = has_color(guest.screendump(), RED)
    press_and_wait(guest, "backspace")
    return None if found else "the main screen lost its scrollback"


def check_sgr_colors(guest):
    command = "clear; printf '\\033[41m R \\033[42m G \\033[104m B \\033[m\\n\\033[1;93mYYYY\\033[m\\n'"
    error = run_case(guest, command, 0, [], ())
    if error:
        return error
    wanted = (RED, GREEN, BRIGHT_BLUE, BRIGHT_YELLOW)
    screen = settled_screen(guest, lambda screen: set(wanted) <= set(pixels_of(screen)))
    if screen is None:
        return "no screendump"
    colors = set(pixels_of(screen))
    missing = [name for name, color in (("41 red", RED), ("42 green", GREEN), ("104 bright blue", BRIGHT_BLUE),
                                         ("1;93 bright yellow", BRIGHT_YELLOW)) if color not in colors]
    return f"colors not on screen: {missing}" if missing else None


def check_stderr_red(guest):
    error = run_case(guest, "clear; ls /no-such-file-for-red; true", 0, [], ())
    if error:
        return error
    count = lambda screen: sum(1 for pixel in pixels_of(screen) if is_reddish(pixel))
    red = count(settled_screen(guest, lambda screen: count(screen) > 20))
    return None if red > 20 else f"stderr text is not red ({red} red pixels)"


def check_stderr_explicit_color(guest):
    error = run_case(guest, "clear; printf '\\033[32mgreen-on-stderr\\033[m\\n' >&2", 0, [], ())
    if error:
        return error
    pixels = pixels_of(settled_screen(guest, lambda screen: any(is_greenish(pixel) for pixel in pixels_of(screen))))
    red = sum(1 for pixel in pixels if is_reddish(pixel))
    green = sum(1 for pixel in pixels if is_greenish(pixel))
    return None if red == 0 and green > 20 else f"explicit color on stderr: {green} green and {red} red pixels"


def check_stdout_stderr_order(guest):
    # Three lines from one process, without a pause: green on stdout, red
    # on stderr, blue on stdout. They must appear in that order.
    command = "clear; printf '\\033[32mfirst\\033[m\\n'; echo second >&2; printf '\\033[34mthird\\033[m\\n'"
    error = run_case(guest, command, 0, [], ())
    if error:
        return error
    screen = settled_screen(guest, lambda screen: any(is_bluish(pixel) for pixel in pixels_of(screen)))
    kinds = row_kinds(screen, {"red": is_reddish, "green": is_greenish, "blue": is_bluish})
    colored = [kind for kind in kinds if kind]
    expected = [{"green"}, {"red"}, {"blue"}]
    return None if colored == expected else f"rows in the wrong order: {colored}"


def is_text_edge(pixel):
    """An anti-aliased edge pixel of white text on black: a gray. The
    cursor block is pure white and has none."""
    r, g, b = pixel
    return r == g == b and 40 <= r <= 220


def text_rows(screen):
    """Indexes of the text rows that hold white text (edge pixels)."""
    return [index for index, kinds in enumerate(row_kinds(screen, {"text": is_text_edge})) if kinds]


def check_prompts_not_red(guest):
    # su asks for the password on /dev/tty; the kernel draws it through
    # bzdisplayd's stdout pipe, in white. The shell su starts (a nested
    # interactive sh) and passwd's prompts must not be red either. Each
    # prompt is awaited on the serial log first (a /dev/tty write reaches
    # the UART as is), then on the screen.
    def no_red_and_rows(screen, rows):
        return not any(is_reddish(pixel) for pixel in pixels_of(screen)) and len(text_rows(screen)) >= rows
    guest.mark()
    guest.type("clear; su")
    steps = (("the su password prompt", r"Password: ", 1, "system<ret>"),
             ("the nested shell's prompt", r"Bazzulto sh[\s\S]*\$ ", 3, "passwd<ret>"),
             ("the passwd prompt", r"New password: ", 5, "<ctrl-c>"))
    for name, pattern, rows, keys in steps:
        if not guest.wait_for(pattern, COMMAND_TIMEOUT, stdout_only=False):
            return f"{name}: not on the serial log"
        screen = settled_screen(guest, lambda screen: no_red_and_rows(screen, rows))
        if screen is None or not no_red_and_rows(screen, rows):
            red = 0 if screen is None else sum(1 for pixel in pixels_of(screen) if is_reddish(pixel))
            return f"{name}: {red} red pixels, {0 if screen is None else len(text_rows(screen))} text rows"
        guest.mark()
        for key in key_sequence(keys):
            guest.press(key)
    time.sleep(1)
    guest.type(f"exit")
    guest.type(f"echo {MARKER} $?")
    return None if guest.wait_for(MARKER + r" (\d+)", COMMAND_TIMEOUT) else "timeout"


def pixel_at(screen, x, y):
    width, _, data = screen
    offset = (y * width + x) * 3
    return tuple(data[offset:offset + 3])


def row_middle(row):
    return TEXT_TOP + row * LINE_HEIGHT + LINE_HEIGHT // 2


BLUE, MAGENTA = (0, 0, 238), (205, 0, 205)


def check_erase_uses_background(guest):
    # ESC[2J after ESC[44m makes every cell blue; ESC[K after ESC[42m
    # makes the rest of the row green (BCE, as xterm).
    command = "clear; printf '\\033[44m\\033[2J\\033[H\\033[42mgreen\\033[K\\033[m\\n'"
    error = run_case(guest, command, 0, [], ())
    if error:
        return error
    width = guest.screendump()[0]
    screen = settled_screen(guest, lambda screen: pixel_at(screen, width - 2, row_middle(0)) == GREEN)
    if pixel_at(screen, width - 2, row_middle(0)) != GREEN:
        return f"ESC[K: the end of the row is {pixel_at(screen, width - 2, row_middle(0))}, not green"
    if pixel_at(screen, width // 2, row_middle(20)) != BLUE:
        return f"ESC[2J: the middle of the screen is {pixel_at(screen, width // 2, row_middle(20))}, not blue"
    # Lines scrolled in at the bottom take the background too: once seq
    # scrolls, whole rows are magenta, not only the cells of the digits.
    error = run_case(guest, "clear; printf '\\033[45m'; seq 80; printf '\\033[m\\n'", 0, [], ())
    if error:
        return error
    screen = settled_screen(guest, lambda screen: pixel_at(screen, width - 2, row_middle(10)) == MAGENTA)
    rows = sum(1 for row in range(30) if pixel_at(screen, width - 2, row_middle(row)) == MAGENTA)
    return None if rows >= 25 else f"only {rows} scrolled-in rows are magenta to the edge"


def check_alternate_screen_uses_background(guest):
    guest.mark()
    guest.type(f"clear; tput setab 4; tput smcup; sleep 4; tput rmcup; tput sgr0; echo {MARKER} $?")
    time.sleep(2)
    screen = guest.screendump()
    width = screen[0]
    if pixel_at(screen, width // 2, row_middle(20)) != BLUE:
        return f"the alternate screen is {pixel_at(screen, width // 2, row_middle(20))}, not blue"
    if not guest.wait_for(MARKER + r" (\d+)", COMMAND_TIMEOUT):
        return "timeout"
    # Back on the main screen, which was black.
    screen = settled_screen(guest, lambda screen: pixel_at(screen, width // 2, row_middle(20)) == (0, 0, 0))
    return None if pixel_at(screen, width // 2, row_middle(20)) == (0, 0, 0) else "the main screen did not come back"


def check_extended_colors(guest):
    # 48;5;208 is cube color (255, 135, 0); 48;2;10;20;30 that exact color.
    command = "clear; printf '\\033[48;5;208m  \\033[48;2;10;20;30m  \\033[38;5;46;48;5;232m  \\033[m\\n'"
    error = run_case(guest, command, 0, [], ())
    if error:
        return error
    wanted = {(255, 135, 0): "48;5;208", (10, 20, 30): "48;2;10;20;30", (8, 8, 8): "48;5;232"}
    screen = settled_screen(guest, lambda screen: set(wanted) <= set(pixels_of(screen)))
    missing = [name for color, name in wanted.items() if color not in set(pixels_of(screen))]
    return f"colors not on screen: {missing}" if missing else None


def check_trap_redraws_the_line(guest):
    # A trap action that prints while a line is being typed: its output
    # starts on a row of its own (stdout white, stderr red), then the
    # prompt and the text typed so far are drawn again, the same pixels as
    # before, and Enter runs the line.
    command = "clear; trap 'echo TRAPPED; echo TRAP-ERR >&2' USR1; (sleep 4; kill -USR1 $$) > /dev/null &"
    error = run_case(guest, command, 0, [], ())
    if error:
        return error
    guest.mark()
    for key in key_sequence("echo partial"):
        guest.press(key)
    time.sleep(5)
    screen = guest.screendump()
    kinds = row_kinds(screen, {"red": is_reddish, "text": is_text_edge})
    red_rows = [index for index, kind in enumerate(kinds) if "red" in kind]
    if len(red_rows) != 1 or red_rows[0] < 3:
        return f"rows with red: {red_rows} (only TRAP-ERR should be red)"
    error_row = red_rows[0]
    if "text" not in kinds[error_row - 1] or "red" in kinds[error_row + 1]:
        return f"no white TRAPPED row before TRAP-ERR, or a red prompt after it: {kinds[:error_row + 2]}"
    width, _, data = screen
    # "$ echo partial" is 14 cells of 8 pixels after the 8-pixel margin.
    def line(row):
        return [data[((TEXT_TOP + row * LINE_HEIGHT + y) * width) * 3:((TEXT_TOP + row * LINE_HEIGHT + y) * width + 8 + 14 * 8) * 3]
                for y in range(LINE_HEIGHT)]
    if line(error_row + 1) != line(error_row - 2):
        return "the prompt and the typed text were not drawn again the same"
    guest.press("ret")
    if not guest.wait_for(r"partial", COMMAND_TIMEOUT):
        return "Enter did not run the redrawn line"
    return run_case(guest, "trap - USR1", 0, [], ())


def check_big_output_is_fast(guest):
    # 420 KB of text, scrolling all the way. bzdisplayd draws it in about
    # 0.3 s; drawing every scroll and every glyph pixel by pixel took 2.9 s.
    # cat ends when the last 64 KiB are in the pipe, so its time is how fast
    # bzdisplayd reads. The bound (2 s) is generous but fails the old way.
    command = ("od -c /system/bin/sh | head -3000 > /home/user/wide; clear; "
               "time cat /home/user/wide /home/user/wide 2> /home/user/took; set -- $(cat /home/user/took); "
               "echo took-$2; [ ${2%%.*} -lt 2 ] && echo fast-enough")
    return run_case(guest, command, 0, ["fast-enough"], ())


def grid_columns(screen):
    """Columns of bzdisplayd's text grid on this screendump."""
    return (screen[0] - TEXT_LEFT) // CELL_WIDTH


def text_row(screen, row, masked_column=None):
    """The pixels of text row `row`, with the cell at `masked_column`
    blacked out (the blinking cursor)."""
    width, _, data = screen
    lines = []
    for y in range(LINE_HEIGHT):
        start = (TEXT_TOP + row * LINE_HEIGHT + y) * width * 3
        line = bytearray(data[start:start + width * 3])
        if masked_column is not None:
            x = TEXT_LEFT + masked_column * CELL_WIDTH
            line[x * 3:(x + CELL_WIDTH) * 3] = bytes(CELL_WIDTH * 3)
        lines.append(bytes(line))
    return lines


def alphabet(length):
    return "".join(string.ascii_lowercase[index % 26] for index in range(length))


def press_all(guest, keys):
    for key in keys:
        guest.press(key)


def check_wrapped_line_editing(guest):
    # sh's line editor on a line longer than the screen is wide: move left
    # across the wrap, delete and insert there (the rest of the line moves
    # back over the wrap, and its old last cells are erased), go Home and
    # insert (the line moves forward over the wrap), go End. The rows must
    # be the same pixels as the text drawn by printf, and again when the
    # line comes back from the history.
    columns = grid_columns(guest.screendump())
    line = list("echo " + alphabet(columns + 12))
    keys = [key_name(char) for char in line]
    position = len(line)
    keys += ["left"] * 20
    position -= 20
    keys += ["backspace"] * 4
    del line[position - 4:position]
    position -= 4
    keys += ["shift-x", "shift-y"]
    line[position:position] = list("XY")
    keys += ["home"] + ["right"] * 5 + ["shift-q"]
    line.insert(5, "Q")
    keys += ["end"]
    final = "".join(line)
    end = 2 + len(final)  # after "$ "
    rows, cursor = range(end // columns + 1), end % columns
    if end // columns < 1:
        return "the line does not wrap"

    def line_rows(screen):
        return [text_row(screen, row, cursor if row == end // columns else None) for row in rows]

    guest.type("clear")
    time.sleep(2)
    press_all(guest, keys)
    time.sleep(1.5)
    edited = guest.screendump()
    guest.mark()
    guest.press("ret")
    if not guest.wait_for(re.escape(final[5:]), COMMAND_TIMEOUT):
        return f"the edited line did not run as {final!r}"
    guest.type("clear")
    time.sleep(2)
    press_all(guest, ["up", "up"])
    time.sleep(1.5)
    recalled = guest.screendump()
    guest.press("ctrl-c")
    time.sleep(1)
    error = run_case(guest, f"clear; printf '%s\\n' '$ {final}'", 0, [], ())
    if error:
        return error
    time.sleep(1.5)
    expected = line_rows(guest.screendump())
    if line_rows(edited) != expected:
        return "the edited line is not drawn as its text"
    if line_rows(recalled) != expected:
        return "the line recalled from the history is not drawn as its text"
    return None


def check_prompt_after_output_without_newline(guest):
    # `printf abc` leaves the cursor at column 3. The prompt after it must
    # still start at the left margin (sh writes a PROMPT_SP marker, as zsh
    # does: "abc%" stays on its row), or every position on a wrapped line
    # is 3 columns off. A line typed there, moved across the wrap and
    # edited, must be the same pixels as its text printed plainly.
    columns = grid_columns(guest.screendump())
    guest.type("clear; printf abc")
    time.sleep(2)
    line = list("echo " + alphabet(columns + 12))
    keys = [key_name(char) for char in line] + ["left"] * 15 + ["shift-x"]
    line.insert(len(line) - 15, "X")
    final = "".join(line)
    end = 2 + len(final) - 15
    press_all(guest, keys)
    time.sleep(1.5)
    edited = guest.screendump()
    guest.press("ctrl-c")
    time.sleep(1)
    error = run_case(guest, f"clear; printf '%s\\n' '$ {final}'", 0, [], ())
    if error:
        return error
    time.sleep(1.5)
    reference = guest.screendump()
    # The edited line starts on row 1, below "abc%"; the reference on row 0.
    rows = range((2 + len(final) - 1) // columns + 1)
    if [text_row(edited, row + 1, end % columns if row == end // columns else None) for row in rows] != \
       [text_row(reference, row, end % columns if row == end // columns else None) for row in rows]:
        return "the line after unterminated output is not drawn as its text"
    return None


def check_line_taller_than_the_screen(guest):
    # A line of more than rows x columns cells, recalled from the history
    # of a nested sh: its end is on the bottom row with the cursor; Home
    # repaints the screen with the line's first rows ("$ echo 00000 ...");
    # End repaints it with the last ones. Each must be the pixels of the
    # same text printed plainly.
    screen = guest.screendump()
    columns, rows = grid_columns(screen), (screen[1] - TEXT_TOP) // LINE_HEIGHT
    count = rows * columns // 6 + 30
    if (6 + 6 * count) % columns == 0:
        count += 1  # the line's last row must hold text, not only the cursor
    history = "/home/user/.bzsh_history"
    error = run_case(guest, f"i=0; {{ printf 'echo'; while [ $i -lt {count} ]; do printf ' %05d' $i; i=$((i+1)); done; echo; }} > {history}", 0, [], ())
    if error:
        return error
    end = 2 + 4 + 6 * count  # "$ " + "echo" + " %05d" each
    if end <= rows * columns:
        return "the line is not taller than the screen"
    tail = end % columns
    guest.type("clear; sh")
    time.sleep(3)
    press_all(guest, ["up", "up"])
    time.sleep(3)
    recalled = guest.screendump()
    guest.press("home")
    time.sleep(3)
    top = guest.screendump()
    guest.press("end")
    time.sleep(3)
    bottom = guest.screendump()
    guest.press("ctrl-c")
    time.sleep(1)
    guest.type("exit")
    time.sleep(1)
    error = run_case(guest, f"clear; {{ printf '$ '; head -c {3 * columns - 2} {history}; echo; }}", 0, [], ())
    if error:
        return error
    time.sleep(1.5)
    first_rows = [text_row(guest.screendump(), row, 2 if row == 0 else None) for row in range(3)]
    if [text_row(top, row, 2 if row == 0 else None) for row in range(3)] != first_rows:
        return "Home did not show the line's first rows"
    error = run_case(guest, f"clear; dd if={history} bs=1 skip={end - 2 - tail} count={tail} 2> /dev/null; echo", 0, [], ())
    if error:
        return error
    time.sleep(1.5)
    last_row = text_row(guest.screendump(), 0, tail)
    for name, screen in (("the recalled line", recalled), ("End", bottom)):
        if text_row(screen, rows - 1, tail) != last_row:
            return f"{name}: the bottom row is not the line's last row"
    return None


def check_cooked_erase_across_wrap(guest):
    # The kernel's cooked-mode echo of an erase (BS SPACE BS) at the left
    # margin of a row the wrap started goes back to the row above: after
    # typing past the edge, erasing back over it and typing again, the
    # echoed row is the same pixels as the line `read` got, printed below.
    columns = grid_columns(guest.screendump())
    typed = alphabet(columns + 5)
    expected = typed[:columns - 3] + "XYZ"
    guest.type("clear")
    time.sleep(2)
    guest.mark()
    guest.type('read -r x; printf "%s\\n" "$x"')
    time.sleep(1.5)
    press_all(guest, [key_name(char) for char in typed] + ["backspace"] * 8 + ["shift-x", "shift-y", "shift-z", "ret"])
    if not guest.wait_for(re.escape(expected), COMMAND_TIMEOUT):
        return f"read did not get {expected!r}"
    time.sleep(1.5)
    screen = guest.screendump()
    # Row 0: the command; row 1: the echo; row 2: what printf wrote.
    if not text_rows(screen)[:3] == [0, 1, 2]:
        return f"text rows {text_rows(screen)[:4]}, expected the command, the echo and the line"
    return None if text_row(screen, 1) == text_row(screen, 2) else "the echo of the erased line differs from the line"


def check_cursor_movement(guest):
    # Drawn with ESC[A, B, G and J: up 3, down 2, column 3, erase below
    # (row 2 keeps "cc", row 3 and below go), up 1 and an X over "bbbb";
    # then a full row of f (the cursor waits in the deferred wrap) and
    # ESC[A, which ends the wait on the last column of the row above: Y
    # lands there. The rows must be the pixels of the same text printed
    # plainly.
    moved = ("clear; printf 'aaaa\\nbbbb\\ncccc\\n\\033[3A\\033[2B\\033[3G\\033[J\\033[1AX\\033[2B\\n'; "
             "head -c $(tput cols) /dev/zero | tr '\\0' f; printf '\\033[AY\\033[2B\\n'")
    plain = ("clear; printf 'aaaa\\nbbXb\\ncc\\n'; printf \"%$(( $(tput cols) - 1 ))sY\\n\" ''; "
             "head -c $(tput cols) /dev/zero | tr '\\0' f; echo")
    screens = []
    for command in (moved, plain):
        error = run_case(guest, command, 0, [], ())
        if error:
            return error
        time.sleep(1.5)
        screens.append([text_row(guest.screendump(), row) for row in range(5)])
    if screens[0] != screens[1]:
        differing = [row for row in range(5) if screens[0][row] != screens[1][row]]
        return f"rows {differing} differ from the text printed plainly"
    return None


def check_echo_kept_while_display_stalled(guest):
    # bzdisplayd is stopped (by root, for 20 s) while a program fills its
    # stdout pipe with 70000 carriage returns (drawn as nothing), and keys
    # are typed: their echo does not fit in the pipe and waits in the
    # kernel. Once bzdisplayd reads again, the echoed row is on screen:
    # the same pixels as the line `read` got, printed by echo.
    stall = "set -- $(ps -e | grep bzdisplayd); kill -STOP $1; sleep 20; kill -CONT $1"
    command = (f"clear; printf '%s\\n' '{stall}' > /home/user/stall.sh; "
               "printf 'sh /home/user/stall.sh > /dev/null 2>&1 &\\n' | su\n"
               "head -c 70000 /dev/zero | tr '\\0' '\\r'; read -r x; echo \"$x\"")
    error = run_case(guest, command, 0, ["stalled-echo"], ("keys:system<ret>", "keys:stalled-echo<ret>"))
    if error:
        return error
    time.sleep(1.5)
    screen = guest.screendump()
    error = run_case(guest, "clear; echo stalled-echo", 0, [], ())
    if error:
        return error
    time.sleep(1.5)
    reference = text_row(guest.screendump(), 0)
    rows = [row for row in range(len(row_kinds(screen, {}))) if text_row(screen, row) == reference]
    return None if len(rows) >= 2 else f"rows showing stalled-echo: {rows} (the echo and echo's output expected)"


def power_off_case(guest):
    """`shutdown -P` as root ends the machine through PSCI SYSTEM_OFF: QEMU
    exits on its own. Must be the last case."""
    guest.mark()
    guest.type("printf 'shutdown -P\\n' | su")
    press_keys(guest, key_sequence("system<ret>"))
    deadline = time.time() + COMMAND_TIMEOUT
    while time.time() < deadline:
        if guest.process.poll() is not None:
            # An NVMe controller is asked for a normal shutdown first (NVMe
            # Base 3.6) and says so when it does not answer in time.
            if "did not report shutdown complete" in guest.log():
                return "an NVMe controller did not complete its shutdown"
            return None
        time.sleep(0.5)
    _, text = guest.new_output()
    return "kernel panic" if "KERNEL PANIC" in text else "the machine did not power off"


# What the kernel prints while enumerating the PCIe devices QEMU_PCIE gives
# the machine (Makefile), in log order. Matches `PCIE_LOG_PATTERNS` there.
PCIE_ENUMERATION = [
    r"PCIe: segment 0 buses 0-255, ECAM",
    r"0000:00:00\.0 1b36:0008 class 060000 \(host bridge\)",
    r"0000:01:00\.0 1af4:1044",
    r"BAR4 mem64 0x[0-9a-f]+\+0x4000 prefetchable",
    r"\[pcie\] 0000:03:01\.0: BAR 0 not assigned by firmware: device skipped",
    r"0000:41:00\.0 1af4:1044",
    r"PCIe: [0-9]+ function\(s\) usable",
]


def pcie_enumeration_case(guest):
    """The kernel log lists every PCIe function QEMU was given, with its
    BARs, skips the one whose BAR firmware left unassigned, and reaches the
    second root bus (the expander bridge) in the same ECAM window."""
    log = guest.log()
    position = 0
    for pattern in PCIE_ENUMERATION:
        match = re.compile(pattern).search(log, position)
        if not match:
            return f"no {pattern!r} in the kernel log after offset {position}"
        position = match.end()
    return None


def msi_selftest_case(guest):
    """The kernel's own MSI and MSI-X self-tests passed (release 1.1 phase P5):
    an edu device raised an MSI and a virtio-rng raised an MSI-X vector, each
    reaching the CPU as an interrupt through the interrupt controller of this
    configuration. `MSI_VIA` names it as the kernel logs it: `ITS` (GICv3 with
    an ITS) or `GICv2m`, the default (GICv2 and GICv3 with v2m frames)."""
    via = os.environ.get("MSI_VIA", "GICv2m")
    log = guest.log()
    for kind, device in (("MSI", "edu"), ("MSI-X", "virtio-rng")):
        pattern = rf"\[msi\] self-test: {kind} vector of {device} \S+ fired \(INTID \d+ via {via}\)"
        if not re.search(pattern, log):
            return f"no {pattern!r} in the kernel log"
    return None


def data_disk_case(guest):
    """Root and home sit on the disks of this configuration with the logical
    block size it gives them (release 1.1 phase P7, decision D12).
    `NVME_BLOCK_SIZE` (the nvme configurations of `make test-matrix`) or
    `VIRTIO_BLOCK_SIZE` (the virtio-4096 one) is that size. The kernel log
    shows two such disks brought up and the Btrfs root and home mounted from
    them. On an NVMe machine the only virtio-blk disk is the ESP, so the
    volumes can only come from NVMe. Without either variable (every other
    configuration) there is nothing to check."""
    log = guest.log()
    nvme = os.environ.get("NVME_BLOCK_SIZE")
    virtio = os.environ.get("VIRTIO_BLOCK_SIZE")
    if nvme:
        found = re.findall(rf"\[nvme\] \S+: namespace 1: \d+ blocks of {nvme} bytes", log)
        wanted, size = "NVMe", nvme
    elif virtio:
        found = re.findall(rf"\[blk\] disk\w+ initialized .* block {virtio},", log)
        wanted, size = "virtio-blk", virtio
    else:
        return None
    if len(found) != 2:
        return f"expected two {wanted} disks with {size}-byte blocks in the kernel log, found {len(found)}"
    for pattern in (r"\[storage\] Btrfs mounted as / \(label: BAZZULTO\)", r"\[storage\] Btrfs mounted at /home/user \(label: BZZUTHOME\)"):
        if not re.search(pattern, log):
            return f"no {pattern!r} in the kernel log"
    return None


CASES = [
    ("sh: sequence",          "echo alpha; echo beta", 0, ["alpha", "beta"], ()),
    ("sh: command subst",     "echo al$(echo pha)", 0, ["alpha"], ()),
    ("sh: backquote subst",   "X=`echo be`; echo ${X}ta", 0, ["beta"], ()),
    ("sh: and/or",            "false || echo recovered && true", 0, ["recovered"], ()),
    ("sh: pipeline",          "echo one two three | wc -w", 0, ["3"], ()),
    ("sh: 3-stage pipeline",  "ls /data | cat | wc -l", 0, ["3"], ()),
    ("sh: redirect",          "echo data > /home/user/t.txt; wc -c < /home/user/t.txt", 0, ["5"], ()),
    ("sh: double quotes",     'echo "a   b" | wc -c', 0, ["6"], ()),
    ("sh: single quotes",     "echo '$HOME'", 0, ["$HOME"], ()),
    ("sh: quoted default",    'echo ${NOPE:-"x  y"}', 0, ["x  y"], ()),
    ("sh: for loop",          "for i in 1 2 3; do echo n$i; done", 0, ["n1", "n2", "n3"], ()),
    ("sh: exit status",       "ls /nonexistent", 1, [], ()),
    ("sh: exec failure",      "/nope/typo", 126, [], ()),
    ("sh: cd does not truncate a long path", "p=; i=0; while (( i < 300 )); do p=$p./; (( i++ )); done; cd /home/user/${p}missing || echo cd-refused", 0, ["cd-refused"], ()),
    ("sh: -c",                'sh -c "exit 7"', 7, [], ()),
    ("sh: glob",              "cd /system/bin; echo c[a-c]*; cd /", 0, ["cat"], ()),
    ("sh: test builtin",      "[ -d /system ] && [ 3 -lt 10 ] && echo yes-test", 0, ["yes-test"], ()),
    ("sh: arithmetic",        "i=0; while (( i < 3 )); do (( i++ )); done; echo count$i", 0, ["count3"], ()),
    ("sh: printf",            'printf "%s=%03d" n 7', 0, ["n=007"], ()),
    ("sh: local",             "f() { local v=in; echo $v; }; v=out; f; echo $v", 0, ["in", "out"], ()),
    ("sh: append creates",    "echo a >> /home/user/ap; echo b >> /home/user/ap; wc -l < /home/user/ap", 0, ["2"], ()),
    ("sh: background job",    "sleep 1 & wait $!; echo waited $?", 0, ["waited 0"], ()),
    ("sh: cd -",              "cd /system; cd /data; cd -; echo now=$PWD; cd /", 0, ["now=/system"], ()),
    ("sh: jobs -p",           'sleep 5 & p=$!; jobs -p > /home/user/jp; kill $p; wait; read q < /home/user/jp; [ "$q" = "$p" ] && echo jobs-p-ok', 0, ["jobs-p-ok"], ()),
    ("sh: ${x:?} keeps the interactive shell", "echo ${NOPE:?gone}; echo survived $?", 0, ["survived 1"], ()),
    ("sh: division by zero fails the command", "echo $((1/0)); echo status $?", 0, ["status 1"], ()),
    ("proc: MemTotal is the RAM size", "read name kb unit < /proc/meminfo; (( kb > 1800000 && kb <= 2097152 )) && echo memtotal-ok", 0, ["memtotal-ok"], ()),
    ("sh: stderr redirect",   "ls /nope 2> /home/user/err; wc -l < /home/user/err", 0, ["1"], ()),
    ("sh: loop redirects",    "for i in 1 2 3; do echo l$i; done > /home/user/lp; n=0; while read x; do n=$((n+1)); done < /home/user/lp; echo read$n", 0, ["read3"], ()),
    ("sh: shared file offset, output", "{ echo header; ls /data; echo trailer; } > /home/user/so; wc -l < /home/user/so", 0, ["5"], ()),
    ("sh: shared file offset, input", "{ read first; cat | wc -l; } < /home/user/so", 0, ["4"], ()),
    # bz-673 and friends: commands that span lines, traps, completion.
    ("sh: quoted string spans lines at the prompt", 'echo "a\nb" | wc -l\ntrue &&\necho and-continued', 0, ["2", "and-continued"], ()),
    ("sh: ctrl-c abandons a continued line", "echo 'unclosed", 130, [], ("interrupt",)),
    ("sh: (( spans lines", "(( 1 +\n 2 == 3 )) && echo multi-ok", 0, ["multi-ok"], ()),
    ("sh: space inside ${}", "r='37 99'; r=${r% *}; echo r=$r; set -- ${NOPE:-a b}; echo n$#; echo ${NOPE:-\"x  y\"}z", 0, ["r=37", "n2", "x  yz"], ()),
    ("sh: sh script from the current directory", "cd /home/user; printf 'echo script-$1 $0\\n' > s1.sh; sh s1.sh ok; cd /", 0, ["script-ok s1.sh"], ()),
    ("sh: tab completes after ~/", "mkdir -p ~/tabdir; echo tab-content > ~/tabdir/file-tab\ncat ~/tabd\tfi\t", 0, ["tab-content"], ()),
    ("sh: trap runs while the shell waits for a line",
     "rm -f /home/user/trapped; trap 'echo got > /home/user/trapped' USR1; (sleep 1; kill -USR1 $$) &\ncat /home/user/trapped; trap - USR1",
     0, ["got"], ("keys:x<backspace>",)),
    ("sh: EXIT trap runs on ${x:?}", "sh -c 'trap \"echo bye-exit\" EXIT; echo ${NOPE:?gone}; echo not-here'; echo st$?", 0, ["bye-exit", "st1"], ()),
    ("sh: subshells reset traps, $(trap) lists them",
     "sh -c 'trap \"echo t-exit\" EXIT; trap \"\" USR2; (trap); saved=$(trap); echo \"[$saved]\"; trap - EXIT; eval \"$saved\"; (exit 3); echo sub$?; (trap \"echo sub-exit\" EXIT; true)'",
     0, ["trap -- '' USR2", "[trap -- 'echo t-exit' EXIT", "sub3", "sub-exit", "t-exit"], ()),
    ("sh: kill $(jobs -p)", "sleep 100 & sleep 101 & echo j$(jobs | wc -l); kill $(jobs -p); wait; echo n$(jobs | wc -l)", 0, ["j2", "n0"], ()),
    ("sh: printf %b and \\xHH", "printf '%b|\\x41\\x42|%b\\n' 'a\\tb' '\\0101'; printf '%b' 'stop\\cnot'; echo; /system/bin/printf '\\x41%b\\n' '\\x42'", 0, ["|AB|A", "stop", "AB"], ()),
    ("sh: exec here-document larger than a pipe write",
     "{ echo 'exec <<EOF'; seq 5000; echo EOF; echo 'n=0; while read x; do n=$((n+1)); done; echo lines=$n; sleep 1; :; z=0; for f in /proc/[0-9]*/status; do grep PPid $f | grep -qw $$ && grep -q zombie $f && z=$((z+1)); done; echo zombies=$z'; } > /home/user/hd.sh; sh /home/user/hd.sh",
     0, ["lines=5000", "zombies=0"], ()),
    ("sh: ctrl-z in $() is ignored, as in dash", "echo sub$(sleep 3)done", 0, ["subdone"], ("suspend",)),
    ("jobs: a stopped stage stops its pipeline job",
     "sh -c 'echo $$ > /home/user/stagepid; exec sleep 100' | cat & sleep 1; kill -STOP $(cat /home/user/stagepid); sleep 1; jobs; kill %1; wait",
     0, ["[1] Stopped"], ()),
    ("coreutils: id",         "id", 0, ["uid=1000(user)"], ()),
    ("coreutils: ps",         "ps", 0, ["CMD", "sh", "ps"], ()),
    ("libc: hello",           "/data/test/test_hello", 0, ["All libc tests passed."], ("yes",)),
    ("libc: stdlib",          "/data/test/test_stdlib", 0, ["PASS test_stdlib"], ("yes",)),
    ("libc: string",          "/data/test/test_string", 0, ["PASS test_string"], ("yes",)),
    ("libc: time",            "/data/test/test_time", 0, ["PASS test_time"], ("yes",)),
    ("libc: signal",          "/data/test/test_signal", 0, ["PASS test_signal"], ("yes",)),
    ("libc: pthread",         "/data/test/test_pthread", 0, ["PASS test_pthread"], ("yes",)),
    ("libc: file i/o",        "/data/test/test_file", 0, ["PASS test_file"], ("yes",)),
    ("libc: mprotect",        "/data/test/test_mprotect", 0, ["PASS test_mprotect"], ("yes",)),
    # "always" so the program may exec itself without a second prompt.
    ("memory: copy-on-write", "/data/test/test_memory", 0, ["PASS test_memory cow"], ("always",)),
    ("memory: no leak on exit, exec", "/data/test/test_memory leak", 0, ["PASS test_memory leak"], ()),
    ("libc: run-time code (JIT cache sync)", "/data/test/test_jitcache", 0, ["PASS test_jitcache"], ("yes",)),
    ("libc: FIFO and socket on Btrfs", "/data/test/test_special", 0, ["PASS test_special"], ("yes",)),
    ("btrfs: write cache, fsync, sync, commit= timer", "/data/test/test_sync", 0, ["PASS test_sync"], ("yes",)),
    ("libc: *at calls with a directory fd, access modes", "/data/test/test_atcalls", 0, ["PASS test_atcalls"], ("yes",)),
    ("btrfs: commit= mount option", "cat /proc/btrfs", 0, ["BAZZULTO commit=5 ", "BZZUTHOME commit=5 "], ()),
    ("btrfs: another process runs during a long disk write", "/data/test/test_diskwait", 0, ["PASS test_diskwait"], ("yes",)),
    ("btrfs: sync command commits", "sync; echo cached > /home/user/sc; grep -c 'BZZUTHOME.*dirty=1' /proc/btrfs; sync; grep -c 'BZZUTHOME.*dirty=0' /proc/btrfs; cat /home/user/sc; rm /home/user/sc", 0, ["1", "1", "cached"], ()),
    ("libc: signals interrupt IPC waits", "/data/test/test_ipcintr", 0, ["PASS test_ipcintr"], ("yes",)),
    ("libc: poll, ppoll, select, pselect, epoll really wait", "/data/test/test_poll", 0, ["PASS test_poll"], ("yes",)),
    ("libc: a thread asleep in I/O does not hold the descriptor table", "/data/test/test_fdthreads", 0, ["PASS test_fdthreads"], ("yes",)),
    # "always": the program spawns itself, and spawn asks again otherwise.
    ("libc: spawn closes FD_CLOEXEC descriptors", "/data/test/test_spawnfd", 0, ["PASS test_spawnfd"], ("always",)),
    ("libc: renameat2 NOREPLACE and EXCHANGE", "/data/test/test_rename2", 0, ["PASS test_rename2"], ("yes",)),
    # The same on tmpfs: /tmp is a tmpfs anyone may write to (FHS 3.0 §3.18).
    ("libc: renameat2 EXCHANGE on tmpfs", "stat -c %a /tmp; /data/test/test_rename2 /tmp/rename2_t", 0, ["1777", "PASS test_rename2"], ("yes",)),
    ("libc: statx of a pipe, socket, terminal", "/data/test/test_statx", 0, ["PASS test_statx"], ("yes",)),
    ("libc: fp state",        "/data/test/test_fpstate", 0, ["PASS test_fpstate"], ("yes",)),
    ("libc: process, signals", "/data/test/test_process", 0, ["PASS test_process"], ("yes",)),
    ("dynlink: libc.so",      "/data/test/test_dynamic", 0, ["PASS test_dynamic"], ("yes",)),
    ("dynlink: process, signals", "/data/test/test_dynprocess", 0, ["PASS test_process"], ("yes",)),
    ("dynlink: libbsl min",   "/data/test/test_bsl_minimal", 0, ["PASS test_bsl_minimal"], ("yes",)),
    ("dynlink: libbsl",       "/data/test/test_bsl", 0, ["PASS test_bsl"], ("yes",)),
    ("fs: create, append",    "cd /home/user; mkdir d; echo one > d/f; echo two >> d/f; wc -l < d/f; cd /", 0, ["2"], ()),
    ("fs: copy is identical", "cp /system/bin/sh /home/user/d/c; diff /home/user/d/c /system/bin/sh && echo same", 0, ["same"], ()),
    ("fs: rename, remove",    "mv /home/user/d/f /home/user/g; wc -l < /home/user/g; rm /home/user/g /home/user/d/c; ls /home/user/d | wc -l", 0, ["2", "0"], ()),
    ("fs: 1000-byte path",   "n=nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn; p=/data/temp/L; i=0; while (( i < 20 )); do p=$p/$n; (( i++ )); done; echo len${#p}; mkdir -p $p && echo deep | tee $p/f > /dev/null; cat $p/f; rm $p/f; ls $p | wc -l", 0, ["len992", "deep", "0"], ()),
    ("fs: path over PATH_MAX", "n=nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn; p=/data/temp; i=0; while (( i < 90 )); do p=$p/$n; (( i++ )); done; echo len${#p}; mkdir $p 2>&1 | cat", 0, ["len4420", "File name too long"], ()),
    ("fs: read after unlink", "mkdir /data/temp/fs_u; cd /data/temp/fs_u; seq 500 > ul; { rm ul; ls ul; cat | wc -l; } < ul; echo u$(ls | grep -c '^ul$'); cd /", 0, ["500", "u0"], ()),
    ("fs: rename replaces",   "mkdir /data/temp/fs_r; cd /data/temp/fs_r; echo old > ra; echo new > rb; { mv rb ra; cat; } < ra; cat ra; echo c$(ls | grep -c '^r[ab]$'); cd /", 0, ["old", "new", "c1"], ()),
    ("fs: rename directory",  "mkdir /data/temp/fs_d; cd /data/temp/fs_d; mkdir -p m1/in; echo x > m1/in/f; mkdir m2; mv m1 m2/m; cat m2/m/in/f; ls m1; echo e$?; mv m2 m2/m/in; echo s$?; mv m2/m/in/f m2/g; ls m2/m/in | wc -l; cd /", 0, ["x", "e1", "s1", "0"], ()),
    ("fs: 60 files",          "cd /home/user; for a in 1 2 3 4 5 6; do for b in 0 1 2 3 4 5 6 7 8 9; do echo $a$b > n$a$b; done; done; ls | wc -l; cat n37; cd /", 0, ["61", "37"], ()),
    ("fs: symlink, hard link", "cd /home/user; mkdir s; echo data > s/f; ln -s s/f rel; ln s/f hard; cat rel hard | wc -l; cd /", 0, ["2"], ()),
    ("fs: rmdir refuses non-empty", "rmdir /home/user/s", 1, [], ()),
    ("fs: chmod is enforced", "echo secret > /home/user/p; chmod 000 /home/user/p; cat /home/user/p", 1, [], ()),
    ("coreutils: find, sed",  "find /home/user/s -name f | sed 's/home/HOME/'", 0, ["/HOME/user/s/f"], ()),
    ("coreutils: tar round trip", "cd /home/user; tar -cf a.tar s && tar -xf a.tar -C /data/temp && cat /data/temp/s/f; cd /", 0, ["data"], ()),
    ("services: bzctl",       "bzctl status shell", 0, ["running"], ()),
    # bzinit restart backoff, control socket and service logs (bz-ryy). The
    # test-* services (userspace/config/services) are dormant fixtures; root
    # commands go through su, whose password is "system".
    ("services: test fixtures start stopped", "bzctl status test-crash; bzctl status test-sleeper", 0, ["test-crash          stopped", "test-sleeper        stopped"], ()),
    ("services: a user may not control services", "bzctl stop shell 2>&1 | cat; bzctl stop shell 2> /dev/null; echo s$?; bzctl start test-sleeper 2> /dev/null; echo t$?; bzctl status shell", 0, ["permission denied: only root may control services", "s1", "t1", "running"], ()),
    ("services: crash loop backs off, then fails",
     "printf 'bzctl start test-crash\\n' | su; i=0; while ! grep -q '^test-crash failed' /data/logs/services.state && (( i < 40 )); do sleep 1; (( i++ )); done; (( i >= 6 )) && echo backoff-took-time; bzctl status test-crash; grep test-crash /data/logs/bazzulto.log | grep -c 'restarting in' | sed s/^/count/; grep test-crash /data/logs/bazzulto.log | grep -c 'restarting in 8 s' | sed s/^/capped/; grep test-crash /data/logs/bazzulto.log | grep 'restarting in\\|failed:' | sed 's/.*service .test-crash. //'",
     0, ["backoff-took-time", "test-crash          failed", "count4", "capped0", "restarting in 1 s", "restarting in 2 s", "restarting in 4 s", "failed: 5 quick exits in a row"], ("keys:system<ret>",)),
    ("services: restart clears failed, stop keeps a waiting service down",
     "printf 'bzctl restart test-crash\\nbzctl status test-crash | grep -q failed || echo not-failed\\nsleep 2\\nbzctl stop test-crash\\n' | su; sleep 3; bzctl status test-crash | grep -q stopped && echo stays-stopped",
     0, ["not-failed", "stays-stopped"], ("keys:system<ret>",)),
    ("services: stop falls back to SIGKILL and keeps the service down",
     "printf 'bzctl start test-sleeper\\nsleep 1\\nbzctl status test-sleeper | sed s/^/root-/\\nbzctl stop test-sleeper\\n' | su; sleep 3; bzctl status test-sleeper | grep -q stopped && echo stopped-after-kill; grep test-sleeper /data/logs/bazzulto.log | grep -c 'sent SIGKILL' | sed s/^/kills/; sleep 2; bzctl status test-sleeper | grep -q stopped && echo stays-stopped",
     0, ["root-test-sleeper        running", "stopped-after-kill", "kills1", "stays-stopped"], ("keys:system<ret>",)),
    ("services: start brings a service back, logs and -n",
     "printf 'bzctl start test-sleeper\\n' | su; sleep 1; bzctl status test-sleeper; bzctl logs test-sleeper; echo n$(bzctl logs -n 1 test-sleeper | wc -l); echo m$(bzctl logs test-sleeper -n 5 | wc -l); echo z$(bzctl logs -n 0 test-sleeper | wc -c); ls /data/logs/test-crash.log.1 && echo rotated",
     0, ["test-sleeper        running", "sleeper up", "n1", "m2", "z0", "rotated"], ("keys:system<ret>",)),
    ("services: bzctl error paths",
     "bzctl logs nosuch 2>&1 | cat; bzctl logs nosuch 2> /dev/null; echo a$?; bzctl logs -n x test-sleeper 2>&1 | cat; bzctl logs -n x test-sleeper 2> /dev/null; echo b$?; bzctl bogus 2> /dev/null; echo c$?; bzctl stop 2> /dev/null; echo d$?; bzctl logs ../logs/bazzulto 2>&1 | cat; bzctl logs ../logs/bazzulto 2> /dev/null; echo e$?; printf 'bzctl stop nosuch 2>&1 | cat\\nbzctl stop nosuch 2> /dev/null\\necho f$?\\n' | su\nbzctl | grep -c '^test-' | sed s/^/all/; printf 'bzctl | grep -c ^test- | sed s/^/rootall/\\n' | su\nbzctl status nosuch 2>&1 | cat; bzctl status nosuch 2> /dev/null",
     1, ["no log for service 'nosuch'", "a1", "invalid line count 'x'", "b1", "c2", "d2", "invalid service name", "e1", "unknown service", "f1", "all5", "rootall5", "service 'nosuch' not found"], ("keys:system<ret>", "keys:system<ret>")),
    # A child that outlives its service still reaches the log: bzinit reads
    # the output pipe until every writer closed it, not just until the
    # service exits (test-orphan's child writes two seconds after it).
    ("services: output of a child that outlives its service is kept",
     "printf 'bzctl start test-orphan\\n' | su; sleep 5; grep -c 'parent exits' /data/logs/test-orphan.log | sed s/^/parent/; grep -c 'orphan wrote after its parent' /data/logs/test-orphan.log | sed s/^/orphan/; grep -c 'test-orphan. closed the output' /data/logs/bazzulto.log | sed s/^/forced/",
     0, ["parent1", "orphan1", "forced0"], ("keys:system<ret>",)),
    ("services: a long run resets the quick-exit count",
     "printf 'bzctl start test-slow\\n' | su; sleep 12; bzctl status test-slow | grep -q failed || echo not-failed; (( $(grep test-slow /data/logs/bazzulto.log | grep -c 'restarting in 1 s') >= 2 )) && echo restarted-twice; echo longer$(grep test-slow /data/logs/bazzulto.log | grep -c 'restarting in [2-9]')\nprintf 'bzctl stop test-slow\\n' | su; sleep 1; bzctl status test-slow",
     0, ["not-failed", "restarted-twice", "longer0", "test-slow           stopped"], ("keys:system<ret>", "keys:system<ret>")),
    ("services: bzctl without a control socket",
     "printf 'mv /run/bzinit.sock /run/moved.sock\\nbzctl stop test-sleeper 2>&1 | cat\\nbzctl stop test-sleeper 2> /dev/null\\necho x$?\\nmv /run/moved.sock /run/bzinit.sock\\nbzctl stop test-sleeper\\necho y$?\\n' | su; sleep 2; bzctl status test-sleeper",
     0, ["cannot reach bzinit at /run/bzinit.sock", "x1", "y0", "test-sleeper        stopped"], ("keys:system<ret>",)),
    # The control socket is in /run, the kernel's RAM file system, and
    # bzinit sleeps in poll with no timeout when no deadline is due
    # (blocked; a capped sleep would show "sleeping"). A service stopped by
    # an earlier case may have left a child holding its output pipe, which
    # bzinit keeps reading for up to 30 s (a deadline, so "sleeping"), and a
    # log write may catch it "ready": look once a second for 40 s.
    ("services: control socket in /run, bzinit blocks in poll",
     "ls /run; for i in $(seq 40); do grep -q 'State:.blocked' /proc/1/status && echo init-blocked && break; sleep 1; done; printf 'touch /run/t && echo root-writes\\nrm /run/t\\n' | su; touch /run/u 2> /dev/null || echo user-refused",
     0, ["bzinit.sock", "init-blocked", "root-writes", "user-refused"], ("keys:system<ret>",)),
    ("services: bzinit recreates a missing /data/logs",
     "printf 'mv /data/logs /data/temp/logs-before\\nbzctl start test-sleeper\\n' | su; sleep 1; ls /data/logs; bzctl logs test-sleeper\nprintf 'bzctl stop test-sleeper\\n' | su",
     0, ["bazzulto.log", "services.state", "test-sleeper.log", "sleeper up"], ("keys:system<ret>", "keys:system<ret>")),
    # bzinit reads each service's output from a pipe and rotates the log
    # as soon as it would pass log_max_bytes (300 for test-chatty): the
    # service is not restarted, no line is lost, and the cut is between lines.
    ("services: a chatty service's log is rotated while it runs",
     "printf 'rm -f /data/logs/test-chatty.log /data/logs/test-chatty.log.1\\nbzctl start test-chatty\\n' | su; i=0; while ! grep -q 'chatty done' /data/logs/test-chatty.log 2> /dev/null && (( i < 20 )); do sleep 1; (( i++ )); done; bzctl status test-chatty; echo starts$(grep 'test-chatty. started as' /data/logs/bazzulto.log | wc -l); echo rotations$(grep 'test-chatty. log rotated' /data/logs/bazzulto.log | wc -l); echo lines$(cat /data/logs/test-chatty.log.1 /data/logs/test-chatty.log | grep -c '^chatty line'); l=$(tail -n 1 /data/logs/test-chatty.log.1 | cut -d' ' -f3); f=$(head -n 1 /data/logs/test-chatty.log | cut -d' ' -f3); (( f == l + 1 )) && echo consecutive; (( $(wc -c < /data/logs/test-chatty.log.1) <= 300 )) && echo within-limit; bzctl logs -n 1 test-chatty | sed s/^/logs-/\nprintf 'bzctl stop test-chatty\\n' | su",
     0, ["test-chatty         running", "starts1", "rotations1", "lines30", "consecutive", "within-limit", "logs-chatty done"], ("keys:system<ret>", "keys:system<ret>")),
    # bz-irn: named files get their mode before the directory rule.
    ("fs: special file modes from mkfs_btrfs", "echo secret$(stat -c %a /data/test/root_secret.txt); echo shadow$(stat -c %a /system/config/shadow); cat /data/test/root_secret.txt 2> /dev/null || echo denied; echo public$(stat -c %a /data/test/public.txt); echo tar$(stat -c %a /data/test/pax.tar); echo program$(stat -c %a /data/test/test_hello); echo script$(stat -c %a /data/test/script.sh)", 0, ["secret600", "shadow600", "denied", "public644", "tar644", "program755", "script755"], ()),
    ("fs: system is not writable", "echo x > /data/denied", 1, [], ()),
    ("fs: shared temp",       "echo scratch > /data/temp/t; cat /data/temp/t", 0, ["scratch"], ()),
    ("fs: /dev/null",         "echo gone > /dev/null; wc -c < /dev/null", 0, ["0"], ()),
    ("signal: ctrl-c sleep",  "sleep 100", 130, [], ("interrupt",)),
    ("signal: ctrl-c cat",    "cat", 130, [], ("interrupt",)),
    ("signal: ctrl-c pipeline", "cat | wc -l", 130, [], ("interrupt",)),
    ("signal: ctrl-c builtin loop", "while true; do true; done", 130, [], ("interrupt",)),
    ("signal: ctrl-c command loop", "while true; do id > /dev/null; done", 130, [], ("interrupt",)),
    ("signal: ctrl-c ends wait", "sleep 100 & wait\ns=$?; kill %1; wait; echo w$s", 0, ["w130"], ("interrupt",)),
    ("jobs: ctrl-z, bg, kill", "sleep 100\njobs; bg; jobs; kill %1; sleep 1; jobs", 0, ["[1] Stopped  sleep 100", "[1] sleep 100 &", "[1] Running  sleep 100", "[1] Exit 143  sleep 100"], ("suspend",)),
    ("jobs: ctrl-z, fg", "sleep 3\nfg", 0, ["sleep 3"], ("suspend",)),
    ("jobs: ctrl-z after fg of a running job", "sleep 77 & sleep 1; fg\njobs; kill %1; wait", 0, ["[1] Stopped  sleep 77"], ("suspend",)),
    ("jobs: SIGCONT keeps a running job", "sleep 100 & sleep 1; kill -CONT $!; sleep 1; jobs; kill $!; wait", 0, ["[1] Running  sleep 100"], ()),
    ("jobs: ctrl-z on a pipeline", "cat | wc -l\njobs; kill %1; wait", 0, ["[1] Stopped  cat | wc -l"], ("suspend",)),
    ("jobs: background read stops", "cat & sleep 1; jobs; kill %1; wait", 0, ["[1] Stopped  cat"], ()),
    ("jobs: kill -STOP, -CONT", "sleep 100 & /system/bin/kill -STOP $!; sleep 1; jobs; kill -CONT $!; sleep 1; jobs; kill $!; wait", 0, ["[1] Stopped  sleep 100", "[1] Running  sleep 100"], ()),
    ("libc: job control",     "/data/test/test_jobctl", 0, ["PASS test_jobctl"], ("yes",)),
    # A Ctrl-C typed while the foreground group is empty (a job has just
    # exited, its shell has not taken the terminal back) reaches the next
    # foreground group. "always" first, so no permission prompt takes the key.
    ("jobs: ctrl-c with an empty foreground group (grant)", "/data/test/test_emptyfg prime", 0, ["PASS test_emptyfg prime"], ("always",)),
    ("jobs: ctrl-c with an empty foreground group", "/data/test/test_emptyfg", 0, ["PASS test_emptyfg"], ("interrupt",)),
    ("coreutils: cat files and stdin", "t=/data/temp; echo alpha > $t/c1; echo beta > $t/c2; cat $t/c1 - $t/c2 < $t/c2 | cksum", 0, ["1899546234 16"], ()),
    ("coreutils: cat continues after an error", "t=/data/temp; echo alpha > $t/c3; cat /nope $t/c3 | wc -c; cat /nope $t/c3 > /dev/null", 1, ["6"], ()),
    ("coreutils: cp into a directory", "t=/data/temp; echo data > $t/p1; mkdir $t/pd; cp $t/p1 $t/p2; cp $t/p1 $t/p2 $t/pd; cat $t/pd/p1 $t/pd/p2 | wc -c", 0, ["10"], ()),
    ("coreutils: cp refuses the same file", "t=/data/temp; echo data > $t/p3; cp $t/p3 $t/p3; echo cp$?; wc -c $t/p3", 0, ["cp1", "5 /data/temp/p3"], ()),
    ("coreutils: mv file and directory", "t=/data/temp; echo moved > $t/m1; mkdir $t/md; mv $t/m1 $t/md; mv $t/md $t/me; wc -c $t/me/m1; mv $t/m1 $t/me", 1, ["6 /data/temp/me/m1"], ()),
    ("coreutils: rm", "t=/data/temp; mkdir $t/rd; echo x > $t/r1; rm $t/r1 $t/rd; echo rm$?; rm -f $t/nope && ls -d $t/rd && ls $t/r1", 1, ["rm1", "/data/temp/rd"], ()),
    ("coreutils: mkdir, rmdir", "cd /data/temp; mkdir -p k/a/b; mkdir -m 700 k2; stat -c %a k2; rmdir -p k/a/b k2; echo rd$?; cd /", 0, ["700", "rd0"], ()),
    ("coreutils: mkdir continues after an error", "mkdir /data/temp/k3 /nope/x /data/temp/k4; echo mk$?; ls -d /data/temp/k4", 0, ["mk1", "/data/temp/k4"], ()),
    ("coreutils: touch keeps contents", "t=/data/temp; echo keep > $t/t1; touch $t/t1 $t/t2 /nope/t3; echo to$?; wc -c $t/t1 $t/t2", 0, ["to1", "5 /data/temp/t1", "0 /data/temp/t2"], ()),
    ("coreutils: head", 't=/data/temp; printf "ha\\nhb\\nhc\\nhd\\n" > $t/h1; head -3 $t/h1 | cksum; head -n 1 $t/h1 $t/h1 | cksum; head -n 1 /nope', 1, ["1038383963 9", "1921713007 51"], ()),
    ("coreutils: tail", 't=/data/temp; printf "ta\\ntb\\ntc\\ntd" > $t/t5; tail -2 $t/t5 | cksum; tail -n +2 $t/t5 | cksum; tail /nope', 1, ["1648581394 5", "1683027360 8"], ()),
    ("coreutils: wc", 't=/data/temp; printf "one two\\nthree\\n" > $t/w1; wc $t/w1; wc -l $t/w1 $t/w1; wc /nope', 1, ["2 3 14 /data/temp/w1", "4 total"], ()),
    ("coreutils: sort, uniq", 't=/data/temp; printf "b\\na\\nb\\nc\\n" > $t/s1; sort $t/s1 | uniq -c | cksum; sort -r $t/s1 | cksum; uniq $t/s1 $t/s2; cksum < $t/s2; sort /nope', 2, ["3596298145 12", "1617812008 8", "1076203891 8"], ()),
    ("coreutils: cut", "t=/data/temp/x1; echo a:b:c:d > $t; cut -d: -f1,3 $t | cksum; cut -d : -f 2- $t | cksum; echo nodelim | cut -d: -f2 | cksum; cut -f0 /nope", 1, ["2646191658 4", "4030461169 6", "794427247 8"], ()),
    ("coreutils: tr", 'echo "Hello World" | tr a-z A-Z | cksum; echo hello | tr -d l | cksum; echo abc | tr "[:lower:]" "[:upper:]" | cksum; tr x', 1, ["347260657 12", "1603650322 4", "2429377640 4"], ()),
    ("coreutils: tee -a", "t=/data/temp; echo one | tee $t/e1 $t/e2 > /dev/null; echo two | tee -a $t/e1 > /dev/null; cat $t/e1 $t/e2 | cksum; echo x | tee /nope/e > /dev/null", 1, ["3760950156 12"], ()),
    ("coreutils: grep", 't=/data/temp/g1; printf "axc\\na.c\\nABC\\n" > $t; grep "a.c" $t | cksum; grep -iv "^a\\.c$" $t | cksum; grep zz $t; echo g$?; grep a /nope', 2, ["2051794963 8", "4242439159 8", "g1"], ()),
    ("coreutils: diff formats", 'cd /data/temp; printf "a\\nb\\nc\\n" > d1; printf "a\\nx\\nc\\nd\\n" > d2; diff d1 d2 | cksum; diff -e d1 d2 | cksum; diff -u d1 d2 | tail -n 6 | cksum; cd /', 0, ["3414625127 24", "2288822140 14", "3931100943 31"], ()),
    ("coreutils: diff status", "t=/data/temp; echo same > $t/d3; echo other > $t/d4; diff $t/d3 $t/d3; echo eq$?; diff $t/d3 /nope; echo err$?; diff $t/d3 $t/d4 > /dev/null", 1, ["eq0", "err2"], ()),
    ("coreutils: cksum", "echo checksum | cksum; echo checksum > /data/temp/k1; cksum /nope /data/temp/k1", 1, ["716070724 9", "716070724 9 /data/temp/k1"], ()),
    ("coreutils: date", "date +%Y-%m | wc -c; date -u +%H:%M | wc -c; date -x", 1, ["8", "6"], ()),
    ("coreutils: df", "df -kP | head -n 1; df -x", 1, ["Filesystem", "1024-blocks", "Mounted on"], ()),
    ("coreutils: kill", "sh -c 'kill -s KILL $$'; echo s$?; kill 99999; echo k$?; kill -s BOGUS 1; echo b$?; kill", 1, ["s137", "k1", "b1"], ()),
    ("coreutils: sleep", "sleep 1 && echo slept; sleep x", 1, ["slept"], ()),
    ("coreutils: env", "env CUVAR=17 | grep CUVAR | cksum", 0, ["2402440537 9"], ()),
    ("coreutils: printf", '/system/bin/printf "%s=%03d %x %c|%5s|%-3s|\\n" n 7 255 xyz ab c | cksum; /system/bin/printf "%s-%d\\n" a 1 b | cksum; /system/bin/printf "%d" zz', 1, ["4082771435 22", "1718124808 8"], ()),
    ("coreutils: printf escapes", '/system/bin/printf "100%%\\ta\\101\\n" | cksum; /system/bin/printf "no-args\\n" x y | cksum', 0, ["1916184972 8", "3042172558 8"], ()),
    ("coreutils: echo", "/system/bin/echo -n a b | cksum; /system/bin/echo c d | cksum", 0, ["4012491184 3", "3092036565 4"], ()),
    ("coreutils: pwd", "cd /data/temp; /system/bin/pwd; cd /", 0, ["/data/temp"], ()),
    ("coreutils: basename, dirname", "{ basename /a/b.txt .txt; basename /; dirname /a/b.txt; dirname /usr/lib/; dirname x; } | cksum; dirname", 1, ["3362300965 14"], ()),
    ("coreutils: time", 'time sh -c "exit 3"', 3, [], ()),
    ("coreutils: time, command not found", "time /nope/command", 127, [], ()),
    ("coreutils: su", "echo id | su user; su nosuchuser", 1, ["uid=1000(user)"], ()),
    ("coreutils: whoami", "whoami; whoami extra", 1, ["user"], ()),
    ("coreutils: clear", "clear | od -c | head -n 1", 0, ["033   [   2   J 033   [   H"], ()),
    ("coreutils: true, false", "/system/bin/true && echo t$?; /system/bin/false; echo f$?", 0, ["t0", "f1"], ()),
    ("coreutils: ln", 't=/data/temp; echo l > $t/l1; ln $t/l1 $t/l2; ln -s l1 $t/l3; ln -sf l2 $t/l3; stat -c "%h %F" $t/l1 $t/l3; ln $t/l1 $t/l2', 1, ["2 regular file", "1 symbolic link"], ()),
    ("coreutils: ls", "t=/data/temp/ls; mkdir $t $t/d; echo hi > $t/f; ln -s f $t/s; ls -F $t | cksum; ls -a $t | cksum; ls -l $t/s; ls -d $t; ls $t/nope", 1, ["1814766145 8", "2659631294 11", "lrwxrwxrwx", "/data/temp/ls/s -> f"], ()),
    ("coreutils: stat", 'echo abc > /data/temp/st; chmod 640 /data/temp/st; stat -c "%s %a %A %U %F" /data/temp/st /nope', 1, ["4 640 -rw-r----- user regular file"], ()),
    ("coreutils: chmod", "t=/data/temp/cm; echo x > $t; chmod u+x,go-r $t; stat -c %a $t; chmod 600 $t; stat -c %A $t; chmod zz $t", 1, ["700", "-rw-------"], ()),
    ("coreutils: chown", "echo x > /data/temp/co; chown user:user /data/temp/co && echo own-ok; chown nosuchuser /data/temp/co", 1, ["own-ok"], ()),
    ("coreutils: xargs", "echo a b c | xargs -n 2 echo | cksum; echo a | xargs false; echo x$?; echo a | xargs /nope/cmd; echo y$?; echo k | xargs -I% echo [%]", 0, ["694729871 6", "x123", "y127", "[k]"], ()),
    ("coreutils: dd", "t=/data/temp; echo 0123456789 > $t/dd1; dd if=$t/dd1 of=$t/dd2 bs=2 skip=1 count=2 2> $t/dd3; cksum < $t/dd2; grep out $t/dd3; dd bogus=1", 1, ["99497834 4", "2+0 records out"], ()),
    ("coreutils: od", "echo AB | od -c | head -n 1; echo abc | od -A n -x; od -N 4 -c /dev/zero | head -n 1; od /nope", 1, ["0000000   A   B  \\n", " 6261 0a63", "0000000  \\0  \\0  \\0  \\0"], ()),
    ("coreutils: strings", '/system/bin/printf "\\001\\002hello\\003ab\\004world\\n" | strings | cksum; strings /nope', 1, ["3795442390 12"], ()),
    ("coreutils: tty", "echo x > /data/temp/ty; tty; tty < /data/temp/ty", 1, ["/dev/tty", "not a tty"], ()),
    ("coreutils: stty", "stty -echo; stty; stty sane; stty; stty bogus", 1, ["icanon -echo", "icanon echo"], ()),
    ("coreutils: uname", "uname -s; uname -m; uname -z", 1, ["Bazzulto", "aarch64"], ()),
    ("coreutils: uname release", "uname -r; uname -a", 0, ["1.0", "Bazzulto bazzulto 1.0 Bazzulto 1.0 (AArch64) aarch64"], ()),
    ("coreutils: hostname", "hostname; hostname -x", 1, ["bazzulto"], ()),
    ("coreutils: uptime", "uptime; uptime extra", 1, ["1 user", "load average: 0.00"], ()),
    ("coreutils: which", "which -a ls; which sh nosuchcommand", 1, ["/system/bin/ls", "/system/bin/sh"], ()),
    ("coreutils: sync", "sync && echo synced; sync extra", 1, ["synced"], ()),
    ("coreutils: more", "echo paged | more | cksum; more /nope", 1, ["4185927366 6"], ()),
    ("coreutils: sed addresses, in place", 't=/data/temp/e; printf "s1\\ns2\\ns3\\n" > $t; sed -n "2p;\\$p" $t | cksum; sed -e "s/s\\([12]\\)/<\\1>/" -e 3d $t | cksum; sed -i 2q $t; wc -l $t', 0, ["388718171 6", "1073822682 8", "2 /data/temp/e"], ()),
    ("coreutils: find -exec, -type", "t=/data/temp/fd; mkdir -p $t/a; echo one > $t/a/f1; echo two > $t/f2; find $t -type f -exec cat {} + | wc -c; find $t -type d | wc -l; find /nope", 1, ["8"], ()),
    # bz-1zm: a member whose path goes through a symbolic link is skipped;
    # writing it would escape the extraction directory (here into te_out).
    ("coreutils: tar never writes through a symlink", "cd /data/temp; mkdir te te/s1 te/s2 te/dst te_out; cd te/s1; ln -s /data/temp/te_out l; tar -cf ../a.tar l; cd ../s2; mkdir l; echo pwned > l/f; tar -cf ../b.tar l/f; cd ../dst; tar -xf ../a.tar; tar -xf ../b.tar 2>&1 | cat; tar -xf ../b.tar 2> /dev/null; echo x$?; cat /data/temp/te_out/f 2> /dev/null || echo safe; cd /", 0, ["path goes through a symbolic link", "x1", "safe"], ()),
    ("coreutils: tar list, stdout", "cd /data/temp; mkdir tr; echo tarred > tr/f; tar -cf - tr | tar -tf - | cksum; tar -cf tr.tar tr /nope; echo tar$?; cd /", 0, ["1220084396 9", "tar1"], ()),
    ("coreutils: large file through a pipe", "t=/data/temp; dd if=/dev/zero of=$t/z bs=1k count=300 2> /dev/null; cksum $t/z; cat $t/z | tr '\\000' a | grep -v b | wc -c", 0, ["1585839246 307200 /data/temp/z", "307201"], ()),
    ("fs: symlink to a directory", "cd /data/temp; mkdir sd; ln -s sd sl; echo via > sl/f; wc -c sd/f; cd /", 0, ["4 sd/f"], ()),
    ("fs: mv across filesystems", "echo moved > /data/temp/xf; mv /data/temp/xf /home/user/xf; wc -c /home/user/xf; ls /data/temp/xf", 1, ["6 /home/user/xf"], ()),
    ("fs: read of a directory", "cat /data/temp; echo c$?", 0, ["c1"], ()),
    # Relative paths across mounts: /home/user is the second Btrfs volume
    # (disk2.img) mounted over a directory of the root volume. A relative path
    # must reach the mounted volume, not the directory it covers, and ".."
    # must climb back out. The first case is the session that found the bug.
    ("fs: relative paths across mounts, cd into a new directory", "cd /home; cd user; mkdir rp; cd rp && echo \"[$(pwd)]\"; cd /", 0, ["[/home/user/rp]"], ()),
    ("fs: relative paths across mounts, cd ..", "cd /home/user/rp; cd ..; echo \"[$(/system/bin/pwd)]\"; cd ..; echo \"[$(/system/bin/pwd)]\"; cd user/rp && echo back-in; cd /", 0, ["[/home/user]", "[/home]", "back-in"], ()),
    ("fs: relative paths across mounts, mkdir -p", "cd /home/user/rp; mkdir -p x/y; cd x/y; echo \"[$(pwd)]\"; cd ../..; echo \"[$(pwd)]\"; cd /", 0, ["[/home/user/rp/x/y]", "[/home/user/rp]"], ()),
    ("fs: relative paths across mounts, files", "cd /home; cd user/rp; echo one > f; mv f g; chmod 600 g; stat -c %a g; ln -s g l; cat l; rm g l; echo n$(ls | wc -l); cd /", 0, ["600", "one", "n1"], ()),
    ("fs: relative paths on the root volume", "cd /data; cd temp; mkdir rr; cd rr; mkdir -p x/y; cd x/y; echo \"[$(pwd)]\"; cd ../..; echo one > f; mv f g; chmod 600 g; stat -c %a g; rm g; cd ..; cd ..; echo \"[$(/system/bin/pwd)]\"; cd /", 0, ["[/data/temp/rr/x/y]", "600", "[/data]"], ()),
    # ".." is resolved against the real tree, component by component: what
    # comes before it must exist and be a directory, and after a symbolic
    # link it is the parent of the link's target (POSIX chdir is physical,
    # and so is sh's cd).
    ("fs: cd missing/.. fails", "cd /data/temp; cd nodir/..; echo c$?; echo x > df; cd df/..; echo d$?; mkdir -p dd/ee; cd dd/..; echo \"[$(pwd)]\"; cd /", 0, ["c1", "d1", "[/data/temp]"], ()),
    ("fs: .. after a symlink to a directory elsewhere", "mkdir -p /home/user/tgt/in; echo up > /home/user/tgt/mark; cd /data/temp; ln -s /home/user/tgt/in lk; cat lk/../mark; cd lk/..; echo \"[$(pwd)]\"; cd /", 0, ["up", "[/home/user/tgt]"], ()),
    ("fs: .. across the /home/user mount", "echo across > /home/user/acr; cat /home/user/../user/acr; cd /home/user; cat ../user/acr; cd ../..; echo \"[$(pwd)]\"; cd /", 0, ["across", "across", "[/]"], ()),
    ("fs: relative symlink target with ..", "mkdir -p /data/temp/rl/a /data/temp/rl/b; echo target > /data/temp/rl/b/t; ln -s ../b/t /data/temp/rl/a/l; cat /data/temp/rl/a/l; cd /data/temp/rl/a; cat l; cd /", 0, ["target", "target"], ()),
    ("libc: fchdir, physical ..", "/data/test/test_fchdir", 0, ["PASS test_fchdir"], ("yes",)),
    ("signal: kill -0", "kill -0 $$ && echo alive", 0, ["alive"], ()),
    ("tty: ctrl-d ends input", "cat | wc -l", 0, ["0"], ("end-of-file",)),
    ("libc: utimensat",       "/data/test/test_utimensat", 0, ["PASS test_utimensat"], ("yes",)),
    ("kernel: touch", "t=/data/temp/kernel_touch; touch $t; a=$(stat -c %Y $t); sleep 2; touch $t; [ $(stat -c %Y $t) -gt $a ]; echo gt$?", 0, ["gt0"], ()),
    ("kernel: ls -l time", "t=/data/temp/kernel_ls; touch $t; h=$(date +%H); ls -l $t | grep \" $h:\" | wc -l", 0, ["1"], ()),
    ("kernel: hostname", "hostname kernelhost; printf 'hostname kernelhost; echo n=$(uname -n); hostname bazzulto\\n' | su; hostname", 0, ["n=kernelhost", "bazzulto"], ("keys:system<ret>",)),
    ("kernel: tty < /dev/null", "tty < /dev/null", 1, ["not a tty"], ()),
    ("kernel: time true", "time true 2>&1 | grep sys | cut -f2", 0, ["0.0"], ()),
    ("options: rm -r", "t=/data/temp/options_rm; mkdir -p $t/a/b; echo x > $t/a/b/f; ln -s /data/test $t/l; rm -r $t/nope $t; echo e$?; ls $t || echo gone", 0, ["e1", "gone"], ()),
    ("options: rm -r keeps link targets, refuses", "ls /data/test/public.txt; rm -r /; echo r$?; rm -rf .; echo d$?; cp /data /data/temp/options_n; echo n$?", 0, ["/data/test/public.txt", "r1", "d1", "n1"], ()),
    ("options: cp -r", 't=/data/temp/options_cr; mkdir -p $t/s/d; cd $t; echo hi > s/d/f; chmod 750 s/d/f; ln -s d/f s/l; cp -R s c; stat -c "%a %F" c/d/f; ls -l c/l; cd /', 0, ["750 regular file", "c/l -> d/f"], ()),
    ("options: cp -p", "t=/data/temp/options_cpp; echo p > $t; chmod 2750 $t; cp $t $t.a; cp -p $t $t.b; stat -c %a $t.a; stat -c p%a $t.b", 0, ["750", "p2750"], ()),
    ("options: env command", "env -i A=1 B=2 env | cksum; env -u PATH X=5 sh -c 'echo x$X'; env /nope; echo e$?", 0, ["217736315 8", "x5", "e127"], ()),
    ("options: id -ugGn", "id -u; id -un | sed s/^/n/; id -g -n | sed s/^/g/; id -G | wc -w; id -r; echo r$?", 0, ["1000", "nuser", "guser", "r1"], ()),
    ("options: kill -l", "kill -l | wc -w; kill -l 9; kill -l 143; kill -l 99; echo k$?", 0, ["21", "KILL", "TERM", "k1"], ()),
    ("options: sleep fractions", "sleep 0.5 && echo half; sleep 0.01m && echo minute; sleep 1x; echo s$?", 0, ["half", "minute", "s1"], ()),
    ("options: xargs quoting", "echo 'a \"b c\" f\\ g' | xargs -n 1 echo | cksum; echo \"'d e'\" | xargs echo q | cksum; echo \"'x\" | xargs; echo u$?", 0, ["1252493677 10", "3594394346 6", "u1"], ()),
    ("options: head -c", "printf abcdef | head -c 3 | cksum; printf abc | head -c 10 | wc -c; head -c x; echo h$?", 0, ["1219131554 3", "3", "h1"], ()),
    ("options: ps -f names", 'ps -f | grep "^user " | head -n 1 | sed "s/^user .*/psuser/"', 0, ["psuser"], ()),
    ("options: su password hash", 'printf "id -u\\n" | su system | sed s/^/su/\nprintf "id -u\\n" | su system; echo f$?', 0, ["su0", "f1"], ("keys:system<ret>", "keys:bad<ret>")),
    ('text: grep -n -i -c -w -x', 't=/data/temp/text_g1; printf "foo bar\\nFoo\\nbaz\\nfoobar\\n" > $t; (grep -n -i foo $t; grep -c ba $t; grep -w foo $t; grep -x baz $t) | cksum', 0, ['2474650599 39'], ()),
    ('text: grep -E -F -e -H', 't=/data/temp/text_g2; printf "foo bar\\nFoo\\nbaz\\nfoobar\\n" > $t; (grep -E "fo+b|^baz" $t; grep -F -e "o b" -e z $t; grep -Hc Foo $t) | cksum', 0, ['82458328 44'], ()),
    ('text: grep -l -h -q -s, intervals', 't=/data/temp/text_g3; echo xyxy > $t; (grep -ls x /nope $t $t; grep -h y $t $t; grep -E "^(xy){1,2}$" $t) | cksum; grep -qs x /nope $t', 0, ['3586345330 53'], ()),
    ('text: sort -n -u -f -k -t -o', 't=/data/temp/text_s; printf "b 10\\na 9\\nB 2\\na 9\\n" > $t; (sort -n -k2 $t; sort -u -f $t; sort -t " " -k 1,1 -r $t; sort -o $t -u $t; cat $t) | cksum', 0, ['3541873919 60'], ()),
    ('text: uniq -d -u -i -f -s', 't=/data/temp/text_u; printf "a x\\nA x\\nb y\\nc y\\nd\\n" > $t; (uniq -d -i $t; uniq -u -f 1 $t; uniq -c -s 2 $t) | cksum', 0, ['523682994 22'], ()),
    ('text: tr -s -c -C -d', '(echo "aa  bb,,cc" | tr -s " ,"; echo hi yo | tr -cd "a-z\\n"; echo ab12 | tr -C a-z _; echo aabbcc | tr -s a-c x-z; echo abxx | tr -ds b x) | cksum', 0, ['1902473494 26'], ()),
    ('text: sed negation, blocks, ranges', 't=/data/temp/text_e1; printf "1\\n2\\n3\\n4\\n" > $t; printf "2,3\\041d\\n/3/{s/3/x/;{p}}\\n" > $t.s; (sed -f $t.s $t; sed -n "/2/,/3/p" $t) | cksum', 0, ['225810929 10'], ()),
    ('text: sed hold space', 't=/data/temp/text_e2; printf "1\\n2\\n3\\n" > $t; (sed -n "G;h;\\$p" $t; sed x $t; sed -n "H;\\${g;p}" $t) | cksum', 0, ['4251129057 19'], ()),
    ('text: sed n N P D', 't=/data/temp/text_e3; printf "a\\nb\\nc\\nd\\ne\\n" > $t; (sed -n "n;p" $t; sed "N;P;D" $t; sed "N;s/\\n/+/" $t) | cksum', 0, ['2292379075 24'], ()),
    ('text: regex on a 10k line', "t=/data/temp/text_e4;dd if=/dev/zero bs=10k count=1 | tr '\\000' x > $t; echo >> $t; (sed 's/\\(x\\)*/y\\1/' $t; grep -E -c '^(x|y)*$' $t) | cksum", 0, ['2873962514 5'], ()),
    ("findtar: find ( ) -o -prune", "cd /data/temp; mkdir findtar-o; cd findtar-o; mkdir s; touch x.c y.h s/x.c; find . -name s -prune -o \\( -name '*.c' -o -name y.h \\) | cksum; cd /", 0, ["1055616647 16"], ()),
    ("findtar: find precedence, -not", "cd /data/temp; mkdir findtar-n; cd findtar-n; touch x.c y.h; echo p$(find . -name x.c -o -name y.h -type d) q$(find . -type f -not -name '*.c'); cd /", 0, ["p./x.c q./y.h"], ()),
    ("findtar: find -perm", "cd /data/temp; mkdir findtar-p; cd findtar-p; touch a b; chmod 751 a; echo q$(find . -perm -g+x -type f) $(find . -perm /o+w -o -perm 644); cd /", 0, ["q./a ./b"], ()),
    ("findtar: find depth, size, -newer", "cd /data/temp; mkdir -p findtar-s/d; cd findtar-s; echo abc > d/f; echo u$(find . -mindepth 2 -size +3c) v$(find d -newer d/f); cd /", 0, ["u./d/f v"], ()),
    ("findtar: find -mtime, -mmin", "cd /data/temp; mkdir findtar-m; cd findtar-m; touch f; echo w$(find . -mtime -99999 -mmin -99999999 | wc -l)$(find f -mtime +99999); cd /", 0, ["w2"], ()),
    ("findtar: find -print0", "cd /data/temp; mkdir findtar-z; touch findtar-z/a; find findtar-z -name a -print0 | od -c | head -n 1; cd /; find / \\( -name a", 1, ["   r   -   z   /   a  \\0"], ()),
    ("names: non-UTF-8 file", "t=/data/temp/names-b; mkdir $t; cd $t; n=$(printf 'a\\377b'); echo nonutf > $n; ls | od -c | head -n 1; cat $n; cp -r $t $t-copy; ls $t-copy | od -c | head -n 1; rm $n; echo n$(ls | wc -l); cd /", 0, ["   a 377   b  \\n", "nonutf", "n0"], ()),
    ("names: non-UTF-8 arguments", "t=/data/temp/names-a; mkdir $t; cd $t; printf 'x\\376y\\0' | xargs -0 touch; find . -name 'x*' -print0 | od -c | head -n 1; sh -c 'printf %s \"$1\"' sh $(printf 'q\\377') | od -c | head -n 1; cd /", 0, ["   .   /   x 376   y  \\0", "   q 377"], ()),
    ("names: non-UTF-8 environment, cwd", "t=/data/temp/names-e; mkdir $t; d=$t/$(printf 'e\\376'); mkdir $d; env $(printf 'V=\\377') sh -c 'printf %s \"$V\"' | od -c | head -n 1; cd $d; echo \"p$(basename \"$(pwd)\")\" | od -c | head -n 1; echo \"w$(basename \"$PWD\")\" | od -c | head -n 1; cd /", 0, ["0000000 377", "   p   e 376  \\n", "   w   e 376  \\n"], ()),
    ("sh: quoted \"$@\"", "set -- 'a b' '' c; for x in \"$@\"; do echo \"[$x]\"; done; set -- \"$@\"; echo n$#; set --; set -- \"$@\"; echo z$#", 0, ["[a b]", "[]", "[c]", "n3", "z0"], ()),
    ("findtar: tar -tv, stream", "cd /data/temp; t=findtar-t; mkdir -p $t/d; dd if=/dev/zero of=$t/d/z bs=1k count=300; ln -s z $t/d/s; tar -cf $t.tar $t; tar -tvf $t.tar; cd /", 0, ["drwxr-xr-x user/user          0 ", "-rw-r--r-- user/user     307200 ", "findtar-t/d/s -> z"], ()),
    ("findtar: tar long name extract", "a=$(printf %050d 0); d=/data/temp/findtar-x/$a/$a; mkdir -p $d; echo deep > $d/f; tar -cf - $d | tar -xf - -C /home/user; cksum < /home/user$d/f", 0, ["2976348667 5"], ()),
    # pax.tar (Python tarfile, pax format): global header, paxdir 750, paxdir/x 751 with
    # an xattr record, symlink paxdir/l -> x, a 268-byte path; all with mtime 1000000000.
    ("findtar: tar pax, mode, mtime", "cd /data/temp; tar -xf /data/test/pax.tar && stat -c '%a %Y' paxdir paxdir/x; cat paxdir/x; readlink paxdir/l; tar -xf /data/test/pax.tar; echo p$?; cd paxdir/a*; cat b*; cd /", 0, ["750 1000000000", "751 1000000000", "pax", "x", "p0", "long"], ()),
    ("findtar: tar keeps mode", "t=/data/temp/findtar-k; mkdir -p $t/s $t/o; echo a > $t/s/f; chmod 751 $t/s/f; cd $t; tar -cf - s | tar -xf - -C o; stat -c %a o/s/f; cd /", 0, ["751"], ()),
    ("findtar: stty", "stty raw; stty; stty sane; set -- $(stty size); stty rows 30 cols 90; stty size; stty rows $1 cols $2; stty -a; stty isig", 1, ["-icanon -echo", "30 90", "icanon echo"], ()),
    ("findtar: more enter, q", "f=/data/temp/findtar-more; ls /system/bin > $f; set -- $(stty size); stty rows 5; echo m$(more $f | wc -l); stty rows $1", 0, ["m5"], ("keys:<ret>q",)),
    ("findtar: diff -r", "t=/data/temp/findtar-d; mkdir -p $t/a/s $t/b/s; echo 1 > $t/a/s/f; echo 2 > $t/b/s/f; touch $t/a/o; diff -r $t/a $t/b; echo r$?", 0, ["Only in /data/temp/findtar-d/a: o", "diff -r /data/temp/findtar-d/a/s/f /data/temp/findtar-d/b/s/f", "r1"], ()),
    ("findtar: chmod -R skips links", "t=/data/temp/findtar-c; mkdir -p $t/d; touch $t/o $t/d/f; chmod 600 $t/o; ln -s ../o $t/d/l; chmod -R 750 $t/d; stat -c %a $t/o $t/d/f | cksum", 0, ["759391673 8"], ()),
    ("findtar: chown -R skips links", "t=/data/temp/findtar-w; mkdir $t; ln -s /system/bin/ls $t/l; touch $t/f; chown -R user:user $t; echo c$?", 0, ["c0"], ()),
    ("newtools: seq", "seq 3 | cksum; seq -s, -w 8 2 12 | cksum; seq 1 0.5 2 | cksum; seq 5 1 | wc -c; seq 1 0 2", 1, ["846835361 6", "4168645482 9", "727756185 12", "0"], ()),
    ("newtools: yes", "yes | head -n 3 | cksum; yes a b | head -n 2 | cksum", 0, ["849583255 6", "3396669156 8"], ()),
    ("newtools: expr", "{ expr 2 + 3 '*' 4; expr abcde : 'ab\\(.*\\)'; expr abc : 'a.'; expr 3 '<' 10 '&' 1; expr length hello; } | cksum; expr 0; echo e$?; expr 1 / 0", 3, ["2229133784 13", "e1"], ()),
    ("newtools: test, [", "/system/bin/test -d /system && /system/bin/[ 3 -lt 10 ] && echo t-ok; /system/bin/test -f /nope; echo f$?; /system/bin/[ 1 = 1", 2, ["t-ok", "f1"], ()),
    ("newtools: readlink, realpath", "t=/data/temp/newtools_rl; mkdir -p $t/d; cd $t; ln -s d s; readlink s; readlink -f s/../s/x; realpath s .; cd /; realpath -e $t/s/nope", 1, ["d", "/data/temp/newtools_rl/d/x", "/data/temp/newtools_rl/d", "/data/temp/newtools_rl"], ()),
    ("newtools: mktemp", 'f=$(mktemp); d=$(mktemp -d /data/temp/newtools_mtXXXX); dirname $f; stat -c "%a %F" $f $d; mktemp /data/temp/newtools_bad', 1, ["/data/temp", "600 regular", "700 directory"], ()),
    ("newtools: du", "t=/data/temp/newtools_du; mkdir -p $t/s; cd $t; seq 1000 > s/f; { du s/f; du -k s/f; du -h s/f; du -s s/f; du -a | wc -l; } | cksum; cd /; du /x", 1, ["2491393387 29"], ()),
    ("newtools: comm", 't=/data/temp/newtools_c; mkdir $t; cd $t; printf "a\\nb\\nd\\n" > 1; printf "b\\nc\\nd\\n" > 2; comm 1 2 | cksum; comm -12 1 2 | cksum; cd /; comm x', 1, ["1370793518 13", "1582836346 4"], ()),
    ("newtools: comm -3", 'mkdir /data/temp/newtools_c3; cd /data/temp/newtools_c3; printf "a\\nb\\n" > 1; printf "b\\nc\\n" > 2; comm -3 1 2 | cksum; cd /', 0, ["3628880082 5"], ()),
    ("newtools: paste", 'mkdir /data/temp/newtools_p; cd /data/temp/newtools_p; printf "1\\n2\\n" > 1; printf "a\\nb\\nc\\n" > 2; paste 1 2 | cksum; paste -d, -s 1 2 | cksum; cd /', 0, ["283668861 11", "1893965160 10"], ()),
    ("newtools: paste stdin", 'printf "x\\ny\\nz\\n" | paste - - | cksum; paste /nope', 1, ["4139159637 7"], ()),
    ("newtools: nl", 'cd /data/temp; printf "a\\n\\nb\\n" > newtools_n; nl newtools_n | cksum; nl -ba -nrz -w3 newtools_n | cksum; nl -nln -s: newtools_n | cksum; nl -bx x', 1, ["1848017199 26", "959597751 17", "2780491118 26"], ()),
    ("newtools: basename -a -s", "basename -a /x/a.c /y/b.c | cksum; basename -s .c /x/a.c /y/b.c | cksum", 0, ["1868665862 8", "2174511615 4"], ()),
    ("newtools: less", "echo short | less | cksum; seq 500 > /data/temp/newtools_l; less /data/temp/newtools_l", 0, ["1575283955 6", "400"], ("keys:/^4.0$<ret>Gq",)),
    ("bsl: System",           "/data/test/bsl_system alpha", 0, ["PASS bsl_system"], ("yes",)),
    ("bsl: IO",               "/data/test/bsl_io", 0, ["PASS bsl_io"], ("yes",)),
    ("bsl: Display",          "/data/test/bsl_display", 0, ["PASS bsl_display"], ("yes",)),
    ("bsl: Concurrency",      "/data/test/bsl_concurrency", 0, ["PASS bsl_concurrency"], ("yes",)),
    ("bsl: Diagnostics",      "/data/test/bsl_diagnostics", 0, ["PASS bsl_diagnostics"], ("yes",)),
    ("exec: rm 300 globbed files", "t=/data/temp/exec_many; mkdir $t; cd $t; for a in 0 1 2; do for b in 0 1 2 3 4 5 6 7 8 9; do for c in 0 1 2 3 4 5 6 7 8 9; do : > a_long_file_name_$a$b$c; done; done; done; echo n$(ls | wc -l); rm a_*; echo n$(ls | wc -l); cd /", 0, ["n300", "n0"], ()),
    ("exec: ARG_MAX, E2BIG", "s=0123456789abcdef; for i in 1 2 3 4 5 6 7 8 9 10 11 12; do s=$s$s; done; expr length $s; /system/bin/true $s $s 2>&1 | cat; /system/bin/true $s $s 2>/dev/null; echo s$?", 0, ["65536", "Argument list too long", "s126"], ()),
    ("pin: raw svc gets SIGSYS", "/data/test/test_rawsvc", 159, ["PASS test_rawsvc child"], ("yes",)),
    ("stress: 20 processes",  "for i in 1 2 3 4 5 6 7 8 9 10; do ls / | wc -l > /home/user/n; cat /home/user/n; done | wc -l", 0, ["10"], ()),
    ("bpm: remember",         "/data/test/test_string", 0, ["PASS test_string"], ("always",)),
    ("bpm: remembered",       "/data/test/test_string; bzpermctl verify /data/test/test_string", 0, ["PASS test_string", "allow"], ()),
    ("bpm: deny",             "/data/test/test_hello", 126, [], ("no",)),
    # bz-fba: any signal wakes a process blocked in exec for a decision. It
    # used to take that wake-up as "no answer" and run with inherited
    # permissions; SIGWINCH (ignored by default) must not grant anything.
    # bz-tc4: a process outside the terminal's session cannot be asked, so
    # an unknown binary is denied at once (the case would time out on a
    # prompt nobody answers otherwise).
    ("bpm: no terminal, no prompt", "/data/test/test_bpmnotty", 0, ["PASS test_bpmnotty"], ("yes",)),
    ("bpm: a signal is not an answer", "/data/test/test_hello & p=$!; while kill -s WINCH $p 2> /dev/null; do :; done; wait $p", 126, [], ("no",)),
    # bz-2i4: the identity covers the ELF header. A copy of the remembered
    # test_string whose entry point differs in one byte has no record and is
    # asked about again (answered "no", so the broken entry never runs).
    ("bpm: entry point change is a new identity", "t=/data/temp/bpm_entry; cp /data/test/test_string $t; printf A | dd of=$t bs=1 seek=24 conv=notrunc 2> /dev/null; bzpermctl verify $t; $t", 126, ["no record"], ("no",)),
    # bz-hb4: Tier 1 is decided by the file exec really runs, not by the
    # text of the path: a link placed in /system/bin and a path that only
    # passes through it both get the prompt.
    ("bpm: symlink in /system/bin is not trusted", "printf 'ln -s /data/test/test_hello /system/bin/bpm_link\\n' | su > /dev/null\n/system/bin/bpm_link", 0, ["All libc tests passed."], ("keys:system<ret>", "yes")),
    ("bpm: .. out of /system/bin is not trusted", "/system/bin/../../data/test/test_hello", 0, ["All libc tests passed."], ("yes",)),
    # bz-hb4: a request longer than permissiond's first buffer is not lost.
    ("bpm: long exec path", "p=/data/temp/bpm_long; i=0; while (( i < 10 )); do p=$p/nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn; (( i++ )); done; mkdir -p $p; cp /data/test/test_hello $p/t; echo len${#p}; $p/t", 0, ["len529", "All libc tests passed."], ("yes",)),
    # bz-xx3: bad pointers to system calls return EFAULT.
    ("usercopy: bad pointers give EFAULT", "/data/test/test_usercopy", 0, ["PASS test_usercopy"], ("yes",)),
    # bz-3xv: a new image starts with clean FP/SIMD registers ("always":
    # the test runs itself again through exec, which would ask again).
    ("libc: fp state of a new image", "/data/test/test_fpleak", 0, ["PASS test_fpleak"], ("always",)),
    ("edit: new file", "f=/data/temp/ed1; rm -f $f; edit $f; cksum $f; stat -c mode=%a $f", 0, ["3795442390 12", "mode=644"],
     ("keys:helo<left>l<end><ret>wx<backspace>orld<ret><backspace><ctrl-s><ctrl-q>",)),
    ("edit: change a line", "f=/data/temp/ed2; printf 'abcdef\\nline2\\n' > $f; chmod 640 $f; edit $f; cksum $f; stat -c mode=%a $f", 0, ["3752840457 15", "mode=640"],
     ("keys:<pgdn><pgup><down><up><right><right><right>XY<end>!<down><home><delete><ctrl-s><ctrl-q>",)),
    ("edit: quit asks to confirm", "f=/data/temp/ed3; echo keep > $f; edit $f; cksum $f", 0, ["Press Ctrl-Q again", "704589907 5"],
     ("keys:x<ctrl-q><ctrl-q>",)),
    # Ctrl-C shows how to quit and changes nothing; the editor keeps
    # running (the x typed after it is saved).
    ("edit: ctrl-c shows help", "f=/data/temp/ed9; echo keep > $f; edit $f; cksum $f", 0, ["Ctrl-Q quits, Ctrl-S saves, Ctrl-F finds", "3982201190 6"],
     ("keys:<ctrl-c>x<ctrl-s><ctrl-q>",)),
    ("edit: search", "f=/data/temp/ed4; printf 'one\\ntwo\\nthree two\\n' > $f; edit $f; cksum $f", 0, ["2775891915 20"],
     ("keys:<ctrl-f>two<esc>Q<ctrl-f>two<down><up><down><ret>Z<ctrl-s><ctrl-q>",)),
    # The save writes a temporary file next to the target, chmods it and
    # renames it over the target, all by the relative name.
    ("edit: save in a new directory of /home/user", "cd /home; cd user; mkdir ed; cd ed; edit testing.txt; cksum testing.txt; cd /", 0, ['"testing.txt" 6 bytes written', "3015617425 6 testing.txt"],
     ("keys:hello<ctrl-s><ctrl-q>",)),
    ("edit: save by relative path on the root volume", "cd /data; cd temp; mkdir ed5; cd ed5; edit t.txt; cksum t.txt; cd /", 0, ['"t.txt" 6 bytes written', "3015617425 6 t.txt"],
     ("keys:hello<ctrl-s><ctrl-q>",)),
    # edit draws on the alternate screen (ESC[?1049h) and leaves it on exit
    # (ESC[?1049l), so "kept-line" is still on the first row afterwards.
    ("edit: alternate screen keeps the shell's screen", "clear; echo kept-line; sleep 4; edit /data/temp/ed6", 0, ["?[?1049h", "?[?1049l"],
     ("keys:<ctrl-q>", "screen-kept")),
    # Killed from another process: on SIGTERM edit and less restore the
    # terminal themselves (their own ESC[?1049l on stdout); SIGKILL cannot be
    # caught, so sh resets the screen after a foreground job dies of a
    # signal. `sh -c '... exec'` leaves the editor's pid in a file for the
    # background killer. The runner types the end marker 3 s after the
    # command, so the setup must be quick (seq, not a 200-turn sh loop):
    # otherwise less is still running and eats the marker's first key.
    ("edit: SIGTERM restores the terminal", "(sleep 1; kill -s TERM $(cat /data/temp/edpid)) & sh -c 'echo $$ > /data/temp/edpid; exec edit /data/temp/ed8'", 143, ["?[m?[?25h?[?1049l"],
     ("keys:",)),
    ("less: SIGTERM restores the terminal", "seq 200 > /data/temp/lessin; (sleep 1; kill -s TERM $(cat /data/temp/lesspid)) & sh -c 'echo $$ > /data/temp/lesspid; exec less /data/temp/lessin'", 143, ["?[?1049l"],
     ("keys:",)),
    ("edit: SIGKILL, sh restores the screen", "clear; echo kept-line; (sleep 6; kill -s KILL $(cat /data/temp/edpid)) & sleep 4; sh -c 'echo $$ > /data/temp/edpid; exec edit /data/temp/ed7'", 137, [],
     ("keys:", "screen-kept")),
    # Account tools (userspace/programs/accounts). passwd and su read
    # /dev/tty, so their answers are typed with "keys:"; what is piped into
    # su is the new shell's commands. The root password is "system".
    ("accounts: passwd is setuid root", "ls -l /system/bin/passwd", 0, ["-rwsr-xr-x"], ()),
    ("accounts: groups", "groups; groups system user; groups nobody; echo g$?", 0, ["system : system", "user : user", "g1"], ()),
    ("accounts: only root adds users", "useradd intruder 2> /data/temp/acc_err; echo u$?; passwd system 2>> /data/temp/acc_err; echo p$?; cat /data/temp/acc_err; grep -q intruder /system/config/passwd || echo not-added", 0, ["only root may add users", "u1", "may not change the password of system", "p1", "not-added"], ()),
    ("accounts: useradd, root sets the password, su logs in",
     "printf 'useradd -G user alice\\npasswd alice\\n' | su\nprintf 'id -un\\n' | su alice | sed s/^/as-/\nprintf 'id -un\\n' | su alice; echo f$?; groups alice; ls -ld /home/alice; [ -e /run/accounts.lock ] || echo no-lock",
     0, ["passwd: password updated", "as-alice", "f1", "alice : alice user", "drwx------", "no-lock"],
     ("keys:system<ret>alicepw<ret>alicepw<ret>", "keys:alicepw<ret>", "keys:wrong<ret>")),
    ("accounts: root changes another user's password",
     "printf 'passwd alice\\n' | su\nprintf 'id -un\\n' | su alice; echo old$?\nprintf 'id -un\\n' | su alice | sed s/^/new-/",
     0, ["old1", "new-alice"], ("keys:system<ret>rootpw<ret>rootpw<ret>", "keys:alicepw<ret>", "keys:rootpw<ret>")),
    ("accounts: a user changes its own password",
     "printf 'passwd\\n' | su alice\nprintf 'id -un\\n' | su alice | sed s/^/own-/",
     0, ["passwd: password updated", "own-alice"], ("keys:rootpw<ret>rootpw<ret>ownpw<ret>ownpw<ret>", "keys:ownpw<ret>")),
    ("accounts: wrong current password leaves shadow unchanged",
     "printf 'cksum /system/config/shadow > /data/temp/acc_a\\n' | su\npasswd; echo p$?\nprintf 'cksum /system/config/shadow > /data/temp/acc_b\\n' | su; diff /data/temp/acc_a /data/temp/acc_b && echo unchanged; grep -q config/shadow /data/temp/acc_b && echo summed",
     0, ["p1", "unchanged", "summed"], ("keys:system<ret>", "keys:wrongpw<ret>", "keys:system<ret>")),
    # Ctrl-C at the prompt: passwd's handler puts ECHO back before it dies
    # of SIGINT. The trap keeps the outer sh alive, so its stty shows the
    # mode passwd left (the interactive shell has not touched it yet).
    ("accounts: Ctrl-C at the passwd prompt restores echo",
     "sh -c \"trap 'echo trapped' INT; passwd; echo p\\$?; stty\"\nprintf 'id -un\\n' | su alice | sed s/^/still-/; [ -e /run/accounts.lock ] || echo no-lock",
     0, ["p130", "icanon echo", "still-alice", "no-lock"], ("interrupt", "keys:ownpw<ret>")),
    ("accounts: useradd -d, -s, -g, -G",
     "printf 'useradd -d /home/dave-home -s /system/bin/false -g user dave\\nuseradd -G user,alice erin\\nuseradd -g nosuch frank 2> /data/temp/acc_g\\necho g$?\\ncat /data/temp/acc_g\\n' | su; grep ^dave: /system/config/passwd; echo dg$(grep -c ^dave: /system/config/group); ls -ld /home/dave-home; groups erin; grep -q frank /system/config/passwd || echo no-frank",
     0, ["dave:x:1002:1000:dave:/home/dave-home:/system/bin/false", "dg0", "drwx------", "dave", "erin : erin user alice", "group 'nosuch' does not exist", "g6", "no-frank"],
     ("keys:system<ret>",)),
    # The lock holds its holder's PID: a live holder means busy (5); once
    # the holder died by SIGKILL, the next tool reclaims the lock.
    ("accounts: busy while the holder lives, reclaimed after SIGKILL",
     "printf 'sleep 60 &\\necho $! > /run/accounts.lock\\nuseradd gina 2> /data/temp/acc_b\\necho b$?\\ncat /data/temp/acc_b\\nkill -9 $!\\nwait $!\\nuseradd gina\\necho r$?\\n' | su; grep -c ^gina: /system/config/passwd | sed s/^/n/; ls /run | grep -c accounts | sed s/^/left/",
     0, ["account files are busy (process", "b5", "r0", "n1", "left0"], ("keys:system<ret>",)),
    # A directory named passwd.new makes the last step (replacing passwd)
    # fail after group and shadow were replaced: useradd must undo them
    # and remove the new home.
    ("accounts: a failed useradd changes nothing",
     "printf 'mkdir /system/config/passwd.new\\ncksum /system/config/group /system/config/shadow /system/config/passwd > /data/temp/acc_before\\nuseradd -G user hank 2> /data/temp/acc_h\\necho h$?\\ncat /data/temp/acc_h\\ncksum /system/config/group /system/config/shadow /system/config/passwd > /data/temp/acc_after\\nrmdir /system/config/passwd.new\\n' | su; diff /data/temp/acc_before /data/temp/acc_after && echo unchanged; ls -d /home/hank 2> /dev/null || echo no-home; [ -e /run/accounts.lock ] || echo no-lock",
     0, ["user 'hank' not added", "h1", "unchanged", "no-home", "no-lock"], ("keys:system<ret>",)),
    # bzdisplayd: colors, stderr in red, scrollback, tput. The screen cases
    # are functions: they type commands and compare screendumps.
    ("display: SGR colors", check_sgr_colors, 0, [], ()),
    ("display: stderr is red", check_stderr_red, 0, [], ()),
    ("display: an explicit color on stderr wins", check_stderr_explicit_color, 0, [], ()),
    ("display: stdout and stderr in write order", check_stdout_stderr_order, 0, [], ()),
    ("display: Shift-PgUp shows the scrollback, a key returns", check_scrollback, 0, [], ()),
    ("display: no scrollback on the alternate screen", check_scrollback_off_in_alternate_screen, 0, [], ()),
    ("display: su, passwd and a nested sh prompt are not red", check_prompts_not_red, 0, [], ()),
    ("display: erase fills with the background color (BCE)", check_erase_uses_background, 0, [], ()),
    ("display: the alternate screen is cleared in the background color", check_alternate_screen_uses_background, 0, [], ()),
    ("display: 256-color and true-color backgrounds", check_extended_colors, 0, [], ()),
    ("display: a big cat is drawn fast", check_big_output_is_fast, 0, [], ()),
    ("sh: a trap that prints while typing redraws the prompt and line", check_trap_redraws_the_line, 0, [], ()),
    ("sh: editing a line that wraps past the screen width", check_wrapped_line_editing, 0, [], ()),
    ("sh: the prompt after output without a newline starts a row", check_prompt_after_output_without_newline, 0, [], ()),
    ("sh: a line taller than the screen", check_line_taller_than_the_screen, 0, [], ()),
    ("display: cooked-mode erase goes back over the wrap", check_cooked_erase_across_wrap, 0, [], ()),
    ("display: key echo waits while bzdisplayd is stalled", check_echo_kept_while_display_stalled, 0, [], ()),
    ("display: cursor up, down, column and erase below", check_cursor_movement, 0, [], ()),
    # Shift-PgUp/PgDn go to bzdisplayd, never to the program reading keys.
    ("display: Shift-PgUp is not delivered to the program", 'read -r x; echo "got[$x]"', 0, ["got[abc]"],
     ("keys:<shift-pgup><shift-pgdn>abc<ret>",)),
    ("tput: cols and lines match stty size", '[ "$(tput lines) $(tput cols)" = "$(stty size)" ] && echo tput-size-ok', 0, ["tput-size-ok"], ()),
    ("tput: escape sequences",
     "for c in 'setaf 1' 'setaf 9' 'setab 4' 'setab 12' 'setaf 208' 'cup 2 3' bold sgr0 el civis cnorm smcup rmcup clear ed cuu1 cud1 'cuu 3' 'cud 12' 'hpa 4'; do tput $c | od -An -c; done",
     0, ["033   [   3   1   m", "033   [   9   1   m", "033   [   4   4   m", "033   [   1   0   4   m",
         "033   [   3   8   ;   5   ;   2   0   8   m",
         "033   [   3   ;   4   H", "033   [   1   m", "033   [   m", "033   [   K", "033   [   ?   2   5   l",
         "033   [   ?   2   5   h", "033   [   ?   1   0   4   9   h", "033   [   ?   1   0   4   9   l",
         "033   [   H 033   [   2   J", "033   [   J", "033   [   A", "033   [   B", "033   [   3   A",
         "033   [   1   2   B", "033   [   5   G"], ()),
    ("tput: errors", "tput setaf 256; echo a$?; tput nosuch; echo b$?; tput cup 1; echo c$?", 0, ["a2", "b4", "c2"], ()),
    ("sh: read with more names than fields", "printf '\\n' | { read a b; echo \"r[$a][$b]\"; }; echo x | { read a b c; echo \"s[$a][$b][$c]\"; }", 0, ["r[][]", "s[x][][]"], ()),
    ("sh: alive after tests", "echo still-alive", 0, ["still-alive"], ()),
    # Runs last before the reboot, so the high-water marks cover the whole suite; 48 KiB keeps
    # a quarter of the 64 KiB stacks as margin.
    ("kernel: stack high-water", "cat /proc/kstack; while read name used; do case $name in *_used) [ $used -gt 0 ] && [ $used -lt 49152 ] && echo ok-$name;; esac; done < /proc/kstack", 0, ["ok-boot_stack_used", "ok-process_stack_used"], ()),
    # After the high-water case, which must see the whole suite. /run starts
    # empty at every boot, so bzinit binds its socket again without meeting
    # the name of the first boot.
    ("services: control socket works after a reboot",
     "printf 'reboot\\n' | su\nprintf 'bzctl status shell\\nbzctl start test-sleeper\\necho started$?\\n' | su; sleep 1; bzctl status test-sleeper",
     0, ["shell               running", "started0", "test-sleeper        running"], ("reboot", "keys:system<ret>", "keys:system<ret>")),
    # The boot subset (release 1.1, "Testing"): run alone with CASE_PREFIX=boot:
    # on every QEMU configuration of `make test-matrix`. A shell prompt (the
    # boot itself), keys typed on the virtio keyboard (every case), a file
    # written and read back, Ctrl-C, the firmware's clock, a reboot and a
    # power-off through PSCI. Power-off ends the machine, so it is last.
    ("boot: PCIe functions are enumerated with their BARs", pcie_enumeration_case, 0, [], ()),
    ("boot: MSI and MSI-X vectors reach the CPU", msi_selftest_case, 0, [], ()),
    ("boot: root and home are on the configured disks", data_disk_case, 0, [], ()),
    ("boot: a file written is read back", "echo boot-subset > /home/user/boot-check; cat /home/user/boot-check; rm /home/user/boot-check", 0, ["boot-subset"], ()),
    ("boot: Ctrl-C stops a foreground command", "sleep 30", 130, [], ("interrupt",)),
    ("boot: the clock starts from the firmware's boot time", "date +%Y | grep -v '^1970$' > /dev/null && echo clock-set", 0, ["clock-set"], ()),
    # Without a framebuffer bzdisplayd exits 69 (EX_UNAVAILABLE) and bzinit
    # marks it failed instead of restarting it (uart-only configuration).
    ("boot: bzdisplayd is never restarted", "grep -q \"bzdisplayd' restarting\" /data/logs/bazzulto.log || echo no-display-restart", 0, ["no-display-restart"], ()),
    ("boot: a reboot comes back to the shell", "printf 'reboot\\n' | su\necho back-after-reboot", 0, ["back-after-reboot"], ("reboot", "keys:system<ret>")),
    ("boot: power off", power_off_case, 0, [], ()),
]

KEYS = {" ": "spc", "\n": "ret", "\t": "tab", "-": "minus", "=": "equal", "/": "slash", ".": "dot",
        ",": "comma", ";": "semicolon", "'": "apostrophe", "\\": "backslash",
        "[": "bracket_left", "]": "bracket_right", "`": "grave_accent"}
SHIFTED = {"!": "1", "@": "2", "#": "3", "$": "4", "%": "5", "^": "6", "&": "7", "*": "8",
           "(": "9", ")": "0", "_": "minus", "+": "equal", "?": "slash", ">": "dot",
           "<": "comma", ":": "semicolon", '"': "apostrophe", "|": "backslash",
           "{": "bracket_left", "}": "bracket_right", "~": "grave_accent"}


def key_name(char):
    if char in KEYS:
        return KEYS[char]
    if char in SHIFTED:
        return "shift-" + SHIFTED[char]
    if char.isupper():
        return "shift-" + char.lower()
    return char


def key_sequence(spec):
    """QEMU key names for a spec where <name> is a key and other characters are typed."""
    keys = []
    for name, char in re.findall(r"<([^>]+)>|(.)", spec):
        keys.append(name or key_name(char))
    return keys


class Guest:
    def __init__(self, qemu_command):
        self.directory = tempfile.mkdtemp(prefix="bazzulto-test-")
        self.serial_path = os.path.join(self.directory, "serial.log")
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        command = strip_options(qemu_command, ("-monitor", "-serial", "-display"))
        command += ["-display", "none", "-serial", "file:" + self.serial_path,
                    "-monitor", f"tcp:127.0.0.1:{port},server,nowait"]
        self.process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.monitor = self.connect(port)
        self.offset = 0

    def connect(self, port):
        deadline = time.time() + 10
        while True:
            try:
                connection = socket.create_connection(("127.0.0.1", port), timeout=1)
                connection.settimeout(0.05)
                return connection
            except OSError:
                if self.process.poll() is not None:
                    sys.exit("qemu exited: " + self.process.stderr.read().decode())
                if time.time() > deadline:
                    raise
                time.sleep(0.2)

    def log(self):
        try:
            with open(self.serial_path, "rb") as serial:
                return serial.read().decode("latin1").replace("\r", "")
        except FileNotFoundError:
            return ""

    def new_output(self):
        """Return (stdout text, whole text) written since the last mark()."""
        text = self.log()[self.offset:]
        # Terminal echo (keys typed while a program has ECHO on) may land
        # at the start of a mirror line, so the tag is looked for anywhere.
        stdout = "".join(line.partition("[stdout] ")[2] or "\n"
                         for line in text.split("\n") if "[stdout] " in line)
        return stdout, text

    def mark(self):
        self.offset = len(self.log())

    def press(self, key):
        self.monitor.sendall(f"sendkey {key} 20\n".encode())
        time.sleep(0.05)
        try:
            self.monitor.recv(65536)
        except OSError:
            pass

    def type(self, text):
        for char in text + "\n":
            self.press(key_name(char))

    def wait_for(self, pattern, timeout, stdout_only=True):
        deadline = time.time() + timeout
        while time.time() < deadline:
            stdout, text = self.new_output()
            if "KERNEL PANIC" in text or "--- EXCEPTION:" in text:
                return None
            match = re.search(pattern, stdout if stdout_only else text)
            if match:
                return match
            time.sleep(0.2)
        return None

    def wait_for_in_log(self, text, timeout):
        """Wait for `text` on stdout after the last call (or the case start)."""
        start = getattr(self, "step_offset", self.offset)
        deadline = time.time() + timeout
        while time.time() < deadline:
            log = self.log()
            position = log.find("[stdout] " + text, max(start, self.offset))
            if position >= 0:
                self.step_offset = position + len(text)
                return True
            time.sleep(0.2)
        return False

    def screendump(self):
        """The display as (width, height, RGB bytes), from a QEMU screendump."""
        path = os.path.join(self.directory, "screen.ppm")
        if os.path.exists(path):
            os.remove(path)
        self.monitor.sendall(f"screendump {path}\n".encode())
        deadline = time.time() + 10
        while time.time() < deadline:
            time.sleep(0.5)
            try:
                with open(path, "rb") as image:
                    data = image.read()
            except FileNotFoundError:
                continue
            # Binary PPM: "P6", width, height, maximum value, then RGB rows.
            fields = data.split(maxsplit=4)
            if len(fields) == 5 and fields[0] == b"P6":
                width, height = int(fields[1]), int(fields[2])
                pixels = fields[4]
                if len(pixels) >= width * height * 3:
                    return width, height, pixels[:width * height * 3]
        return None

    def first_text_row(self):
        """Pixels of the first text row of the display, from a screendump."""
        screen = self.screendump()
        if screen is None:
            return None
        width, _, pixels = screen
        # bzdisplayd: 8-pixel top margin, 16-pixel lines.
        return pixels[TEXT_TOP * width * 3:(TEXT_TOP + LINE_HEIGHT) * width * 3]

    def stop(self):
        self.process.terminate()
        self.process.wait()


def strip_options(command, names):
    result, skip = [], False
    for argument in command:
        if skip:
            skip = False
        elif argument in names:
            skip = True
        else:
            result.append(argument)
    return result


def press_keys(guest, keys):
    """Press `keys` 2 s after the line before them was typed, then wait 1 s."""
    time.sleep(2)
    for key in keys:
        guest.press(key)
        time.sleep(0.3)
    time.sleep(1)


def run_case(guest, command, expected_status, expected_output, options):
    if callable(command):
        return command(guest)
    guest.mark()
    screen_before = None
    control = {"interrupt": "ctrl-c", "suspend": "ctrl-z", "end-of-file": "ctrl-d"}
    keys = [[control[option]] for option in options if option in control]
    keys += [key_sequence(option[len("keys:"):]) for option in options if option.startswith("keys:")]
    if "reboot" in options:
        command, _, follow_up = command.partition("\n")
        guest.type(command)
        if keys:
            press_keys(guest, keys.pop(0))
        # One pattern, so the prompt counted is the one after the new boot.
        if not guest.wait_for(r"bzinit: starting[\s\S]*\[stderr\] \$ ", BOOT_TIMEOUT, stdout_only=False):
            return "no shell prompt after the reboot"
        guest.mark()
        command = follow_up
    if keys:
        lines = command.split("\n")
        guest.type(lines.pop(0))
        if "screen-kept" in options:
            time.sleep(1.5)
            screen_before = guest.first_text_row()
            time.sleep(4)
        press_keys(guest, keys.pop(0))
        # Each further key option belongs to the next line. The shell reads
        # whatever is typed while it waits for a line, so a line is typed
        # only once the one before has finished (its step marker is out):
        # otherwise the keys meant for the line's program would reach the
        # shell together with the line.
        while keys and lines:
            guest.type(f"echo {STEP_MARKER}")
            if not guest.wait_for_in_log(STEP_MARKER, COMMAND_TIMEOUT):
                return "timeout before the next line"
            guest.type(lines.pop(0))
            press_keys(guest, keys.pop(0))
        follow_up = "\n".join(lines)
        guest.type(f"{follow_up}; echo {MARKER} $?" if follow_up else f"echo {MARKER} $?")
    else:
        guest.type(f"{command}; echo {MARKER} $?")
    for answer in ("yes", "no", "always"):
        if answer in options:
            if not guest.wait_for(r"Allow execution\?", COMMAND_TIMEOUT):
                return "no permission prompt"
            guest.type(answer)
    match = guest.wait_for(MARKER + r" (\d+)", COMMAND_TIMEOUT)
    stdout, text = guest.new_output()
    # A kernel fault prints "--- EXCEPTION: ..." and halts the machine.
    if "KERNEL PANIC" in text or "--- EXCEPTION:" in text:
        return "kernel panic"
    if not match:
        return "timeout"
    if int(match.group(1)) != expected_status:
        return f"exit status {match.group(1)}, expected {expected_status}"
    missing = [item for item in expected_output if item not in stdout]
    if missing:
        return f"missing output {missing!r}"
    if "screen-kept" in options and (screen_before is None or guest.first_text_row() != screen_before):
        return "the screen before the command was not restored"
    return None


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    guest = Guest(sys.argv[1:])
    failures = 0
    try:
        if not guest.wait_for(r"\[stderr\] \$ ", BOOT_TIMEOUT, stdout_only=False):
            print("FAIL boot: no shell prompt\n" + guest.log()[-3000:])
            return 1
        print("PASS boot")
        # CASE_PREFIX=bsl: runs only the cases whose name starts with it.
        selected = [case for case in CASES if case[0].startswith(os.environ.get("CASE_PREFIX", ""))]
        for name, command, status, output, options in selected:
            error = run_case(guest, command, status, output, options)
            if error is None:
                note = "  (was a known failure: update CASES)" if "known-failure" in options else ""
                print(f"PASS {name}{note}")
            elif "known-failure" in options and error != "kernel panic":
                print(f"KNOWN-FAIL {name}: {error}")
            else:
                failures += 1
                print(f"FAIL {name}: {error}")
                if error == "kernel panic":
                    print(guest.log()[-3000:])
                    break
    finally:
        guest.stop()
    print(f"\n{'OK' if failures == 0 else 'FAILED'}: {failures} failure(s), serial log: {guest.serial_path}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
