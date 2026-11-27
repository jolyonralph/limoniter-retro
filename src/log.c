/* The libretro log interface's function is printf-like, which Rust can't define, so this formats each message
 * and hands it to limoniter_retro_log_line in main.rs, which writes it to stderr.
 * Part of limoniter-retro, GPL-3.0-or-later. */
#include <stdarg.h>
#include <stdio.h>

extern void limoniter_retro_log_line(int level, const char *line);

void limoniter_retro_log(int level, const char *format, ...)
{
    char line[2048];
    va_list arguments;
    if (!format)
        return;
    va_start(arguments, format);
    vsnprintf(line, sizeof line, format, arguments);
    va_end(arguments);
    line[sizeof line - 1] = 0;
    limoniter_retro_log_line(level, line);
}
