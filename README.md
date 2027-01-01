# gps-survey

Surveys a fixed GNSS antenna by way of NRCan's CSRS-PPP service: records
a u-blox receiver's raw data, checks it, and makes the RINEX file the
service takes.
See `DESIGN.md` for why it is as it is and what is not done yet.

    gps-survey init roof          # makes roof/survey.toml: fill it in
    gps-survey capture roof --device /dev/ttyACM0 --bands l1l2
    gps-survey check roof         # is it worth submitting?
    gps-survey submit roof        # sends it to CSRS-PPP, fetches the results
    gps-survey import roof roof/csrs/20261231T223000Z/survey.sum

`import` writes `roof/result.json`; `submit` ends with the line to run.

`submit` needs `unzip`, and a CSRS account in
`~/.config/gps-survey/account.toml`; there is no password to give:

    user_name = "your CSRS user ID"
    email = "you@example.com"     # only to be sent the results as well

It refuses a survey that `check` warns of, or whose orbit products are not
out yet, unless given `--anyway`.  If it ends before the results are there,
`gps-survey fetch roof` gets them: do not submit again.  To use the web page
instead, `gps-survey rinex roof` writes `roof/survey.26O`: upload it as
static, in ITRF, and unpack what comes back in `roof/csrs/`.

`gps-survey average roof` needs no service: it averages the receiver's own
fixes, from `NAV-PVT`.  Give it a full day, the cycle of the ionosphere's
error; from 6 h up it answers with a warning.  Expect meters, not
centimeters: a day of an F9T's was 2.2 m from CSRS-PPP's position in
height.  Its 95 % intervals are for chance alone and do not cover that.

An antenna on one band gets only decimeters from CSRS-PPP.  If one on two
bands was recorded nearby at the same time, and has its `result.json`,
`gps-survey baseline mast --from roof` measures `mast` from `roof` by GPS
L1 carrier phase, to centimeters, and writes `mast/baseline.json`.  It
needs RTKLIB's `convbin` and `rnx2rtkp`, in `PATH` or where `--rtklib`
says, and 10 h recorded by both.  The position is that of the L1 phase
center; for its height set `l1_phase_center_up` in `roof/survey.toml`.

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
