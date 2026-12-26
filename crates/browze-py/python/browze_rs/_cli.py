"""The `browze` command: the Rust command line, compiled into this package."""

import signal
import sys

from browze_rs._browze_rs import cli_main


def main() -> None:
    """Run the command line with `sys.argv` and exit with its exit code."""
    # Python's own handler only acts when `cli_main` returns, for example after an HTTP timeout.
    # The commands that close a session on Ctrl-C install a handler themselves.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    try:
        code = cli_main(sys.argv)
    except KeyboardInterrupt:
        code = 130
    sys.exit(code)


if __name__ == "__main__":
    main()
