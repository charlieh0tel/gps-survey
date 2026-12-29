# gps-survey

Surveys a fixed GNSS antenna by way of NRCan's CSRS-PPP service: checks
a u-blox receiver's raw log and makes the RINEX file the service takes.
See `DESIGN.md` for why it is as it is and what is not done yet.

    gps-survey init roof          # makes roof/survey.toml: fill it in
    cp *.ubx roof/raw/            # logs with RXM-RAWX and MON-VER
    gps-survey check roof         # is it worth submitting?
    gps-survey rinex roof         # writes roof/survey.obs

Upload `survey.obs` to CSRS-PPP as static, in ITRF, and keep what comes
back in `roof/csrs/`.  The service needs an account.

The logs need `NAV-PVT` too, or `approximate_position` set in
`survey.toml`.

License: GPL-3.0-only.
