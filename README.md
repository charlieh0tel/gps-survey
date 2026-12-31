# gps-survey

Surveys a fixed GNSS antenna by way of NRCan's CSRS-PPP service: records
a u-blox receiver's raw data, checks it, and makes the RINEX file the
service takes.
See `DESIGN.md` for why it is as it is and what is not done yet.

    gps-survey init roof          # makes roof/survey.toml: fill it in
    gps-survey capture roof --device /dev/ttyACM0 --bands l1l2
    gps-survey check roof         # is it worth submitting?
    gps-survey rinex roof         # writes roof/survey.26O

Upload `survey.26O` to CSRS-PPP as static, in ITRF, and unpack what comes
back in `roof/csrs/`.  The service needs an account.  In Claude Code with
browser tools, the `csrs-ppp-upload` skill does the upload.  Then:

    gps-survey import roof roof/csrs/survey.sum   # writes roof/result.json

`capture` records 24 h unless `--hours` says otherwise, sets the receiver
up in RAM only, and takes u-blox receivers over USB: an F9
with `--bands`, an M8 that sends raw data (an M8T) without.  Do not use it
on a receiver that serves time.  If the receiver is unplugged or stops
sending raw data it is set up again and a new log begun, but only the
receiver first recorded is.  Give a name from `/dev/serial/by-path`, which
stays with the USB socket, where there is more than one, and run it under
`nohup` or `tmux`: closing its terminal ends it.

Logs made otherwise go in `roof/raw/` as `.ubx` files.  They need
`RXM-RAWX`, `MON-VER`, and `NAV-PVT` or else `approximate_position` set in
`survey.toml`.

License: GPL-3.0-only.
