# gps-survey design

Status, 2027-01-01: `init`, `capture`, `check`, `average`, `baseline`,
`rinex` and `import` work, `capture` over USB only.  It has run on a ZED-F9T-20B and a LEA-M8T-0.
`submit` has run against the service itself; `fetch` only against an
imitation of it.

Surveys a fixed antenna: logs raw GNSS data, makes the RINEX file
NRCan's CSRS-PPP service takes, and imports the position it returns.
The positions are for timing receivers in position hold.

## Decisions

| Topic | Decision |
| --- | --- |
| Accuracy | As close as each antenna allows: centimeters.  30 cm (1 ns) is the most to accept, not the aim. |
| Receivers | ZED-F9T first, on the ANN-MB2; then NEO/LEA-M8T for L1 antennas. |
| Connection | USB or serial on the local host.  The tool owns the port. |
| Language | Rust, on `gps-wire` for UBX. |
| Submission | By the tool, through the web service of NRCan's PPPdirect; by hand in a browser if that fails. |
| Output | Printed report and JSON.  Never writes to a timing receiver. |
| Storage | One directory per survey. |
| RINEX | Own small writer, checked against `convbin`. |

## Flow

    capture -> check -> submit (rinex, upload, fetch) -> import

- `capture`: identify the receiver (`MON-VER`), configure it in RAM
  only, log every byte received to `.ubx`.  Settings already right are
  not sent again.  After a failure of the port, or 10 s of silence, it
  sets the receiver up again and starts a new file.  Default 24 h at
  1 Hz.
- `check`: duration, gaps, satellites per epoch, C/N0, cycle slips,
  signals present.  Says whether the session is worth submitting.
- `average`: the mean of the receiver's own 3D fixes, for a first position
  or a check for gross mistakes.  Prints only.  Fixes a second apart share
  their errors, so the intervals come from the means of blocks of 1, 2, 3
  and 4 h, the widest taken.  They leave out errors that last all day.
  Under a day it warns: over 46 h of an M8T, the mean height of any 6 h
  ranged over 3.9 m, of any 24 h over 0.6 m.
- `baseline`: an antenna's position from that of another nearby, recorded at
  the same time.  RTKLIB solves the GPS L1 double differences of our own
  RINEX files, with the broadcast orbits `convbin` takes from the
  reference's raw logs.  It also solves pieces of about 4 h alone, and
  refuses a result they are not within 5 cm of, one whose ambiguities are
  not fixed, and a reference without two bands.  RTKLIB goes on with the
  reference's last epoch through a gap: such times are left out.  Writes
  `baseline.json`, not `result.json`, which may have CSRS-PPP's own
  position to compare.
- `rinex`: RINEX 3.04 observations at 30 s, from the raw log.  A cycle
  slip in a dropped epoch is carried to the next one kept.
- `submit`: write the RINEX file, upload it, wait up to an hour, unpack the
  results.  Never sends twice by itself: when the answer is unclear it
  says so and stops.
- `fetch`: the waiting and unpacking alone, for the last submission.
- `import`: read the `.sum` file returned; write `result.json`.  Only a
  file of the survey's own marker, dates and an ITRF frame is taken.

Survey directory:

    survey.toml    antenna, dome, ARP height, marker, receiver, notes
    raw/*.ubx      the archive; everything else can be made again
    survey.26O     sent to CSRS-PPP
    csrs/          files returned, untouched; `submit` makes a directory
                   for each submission, named for its time
    result.json    position, sigmas, frame, epoch, dates, products used
    baseline/      RTKLIB's files for `baseline`
    baseline.json  position by way of another survey

## CSRS-PPP constraints

From NRCan's `ppp-info` and `ppp-update` pages and its v5 antenna and
v3 tutorial PDFs, read 2026-12-29.

- Signals: GPS L1 and L2, GLONASS L1 and L2, Galileo E1 and E5a.  GPS
  L5, Galileo E5b and BeiDou are not listed.
- Ambiguities are fixed only with dual-frequency GPS L1/L2 or Galileo
  E1/E5a.  Single-frequency data is processed without.
- It uses the best products there are when a file is submitted:

  | Products | Constellations | Ready |
  | --- | --- | --- |
  | Ultra-rapid | GPS, GLONASS | 90 minutes after the hour |
  | Rapid | and Galileo | 17-18 h after the UTC day ends |
  | Final | and Galileo | 12-15 days after the GPS week ends |

  So Final is there three weeks after any data, and a recording over
  midnight UTC waits for its second day's Rapid.
- The form takes up to 300 MB, named `.yyO` or in an archive.
- An antenna is calibrated only if the header has its exact IGS/NGS
  name.  Otherwise no phase center correction is applied, and NRCan
  says to use the height with caution.

### Web service

NRCan documents none.  This is what `ToPPP.exe` of its PPPdirect 2.2.4
does, read from the program 2026-12-30:

- `POST .../CSRS-PPP/service/submit`, `multipart/form-data`: the file as
  `rfile_upload`, and `sysref` (`ITRF`), `process_type` (`Static`),
  `user_name`, `return_email` (`dummy_email` for none), `nad83_epoch`,
  `v_datum`, `language`, `cmd_process_type` and `ppp_access`.  The answer is
  a key, or a text with `Error` in it.  No password.
- `GET .../results/file?id=KEY&lang=en`, every 10 s, until its header
  `Status` is `done`: then the body is the archive.

It takes our own name in `ppp_access` and `User-Agent`, in place of
PPPdirect's.  On 2026-12-30 it gave, 42 s after the upload, the same result
as for the same file sent by hand, every digit.

Not known yet:

- PPPdirect has no field for "Contribute to passive control maintenance",
  so we send none.  That it then stays off is an assumption.

What each F9T gives CSRS-PPP (bands: integration manual UBX-21040375):

| Variant | Second band | Dual-frequency for CSRS-PPP |
| --- | --- | --- |
| -00B | L2C, E5b | GPS |
| -10B, or -20B in L1/L5 | L5, E5a | Galileo only |

## Antennas

| Antenna | Bands | Calibration | Receiver |
| --- | --- | --- | --- |
| u-blox ANN-MB2 | L1, L2, L5 | none in IGS or NGS files | any F9T; M8T for L1 only |
| NovAtel Pinwheel, model unknown | to be measured | NOV600, 701, 702 and 703 types | by bands |
| Taoglas, model unknown | to be measured | none found in IGS or NGS files | by bands |

Calibrations looked up in `igs20.atx` and `ngs20.atx`, 2026-12-29.

ANN-MB2 (data sheet UBXDOC-963802114-12775 R03):

- Phase center 9.10 mm above the ARP at L1, 6.99 at L2, 6.37 at L5, on a
  120 mm ground plane.  Uncorrected, that is about 1.2 cm of height on two
  bands.  CSRS-PPP's height for it is that of the two bands' phase center:
  12.4 mm less is the ARP's, and 3.3 mm less the L1 phase center's.  The
  tool does not correct it, but for `baseline`, which takes the -3.3 mm
  from `l1_phase_center_up`.
- L1 band is specified to 1602 MHz and GLONASS L1 runs to about 1606, so
  GLONASS may be weaker.
- 3 to 5 V bias, 15 mA; 5 m of RG-174 attached.

NovAtel Pinwheel: find the model if at all possible.

- The L1 phase centers of the calibrated 600, 701, 702 and 703 types
  are 62 to 74 mm above the ARP, so a wrong one of them costs about
  1 cm of height, and none at all about 7 cm.
- The F9T tells the bands, connected directly: no L2C means a 701; L2C
  but no L5, a 600 or 702; both, a 703 (or a 704X, not calibrated).
- Name the nearest calibrated type in `survey.toml`, and say in its
  `notes` that it is a guess.

## L1 antennas

CSRS-PPP cannot fix ambiguities on L1 alone, so an L1 antenna sent to it
directly gets a worse position.  Proposed instead: survey the ANN-MB2 by
CSRS-PPP, then record it and the L1 antenna at the same time, and solve
the short baseline between them on L1 carrier phase (RTKLIB's
`rnx2rtkp`).  Over tens of meters most errors cancel, so centimeters are
within reach.  All the antennas are within a
few meters.  Needs two receivers at once.  Not tried yet.

- It joins L1 phase centers: start from the ANN-MB2's.
- First both receivers on one antenna, through a splitter: the baseline
  must come out zero, to millimeters.
- `rnx2rtkp` solves for a moving antenna on two bands from a rough base
  unless told: static, L1, and the base's position (`-p 3 -f 1 -r X Y Z`).
  It needs a navigation file, which `rinex` does not write.
- Reflections, up to 5 cm on L1, do not show in its error estimate.

`capture` leaves an M8's satellite systems as they are.  Its Galileo needs
a save to battery-backed memory and a hardware reset, and GPS, which the
F9T has too, is enough for a baseline.

## First receiver

ZED-F9T-20B, firmware TIM 2.25, protocol 29.25 (polled 2026-12-29).  It
had the factory signals: GPS L1 C/A, Galileo E1 and E5a, BeiDou, QZSS.
Raw messages were off.  The -20B has no GLONASS.

Two signal sets are of use to CSRS-PPP:

| Set | Dual-frequency | Products needed |
| --- | --- | --- |
| L1 + L5 (factory) | Galileo E1/E5a | Rapid or Final |
| L1 + L2 | GPS L1/L2C | Ultra-rapid or better |

Plan: 24 h of each on the ANN-MB2 without moving it.  The two results
rest on different constellations, so they check the satellites' part and
our phases, but not what they share (see Risks).  The L1 + L2 set works on
this module: 5 to 6 GPS satellites had both signals in the trial.

Changing `CFG-SIGNAL` resets the GNSS subsystem: wait for the
acknowledgment and then 0.5 s (TIM 2.25 interface description, 5.9.19).

After such a reset the F9T sent epochs of week 0, then ones up to tens
of milliseconds off, for 19 and 29 s.  `RXM-RAWX` has its `leapSec` bit
clear until the time is right, so epochs without it are left out.

### 24 hours

L1 + L2, Ultra-rapid products, 2026-12-29 to 30, so GPS alone: 83.9 % of
ambiguities fixed, 95 % intervals of 4 mm north, 3 mm east and 15 mm up.
The trial below was 0.32 m off this, within its own intervals.

### First result

55 minutes of L1 + L2, Ultra-rapid products, 2026-12-29: 95 % intervals
of 0.15 m north, 0.42 m east and 0.40 m up, with no ambiguity fixed.
The receiver's own mean fix was within 0.3 m on each axis.

- Only the 6 GPS satellites with L2C were used: CSRS-PPP drops
  satellites on one band from a file that has two.
- Two of the 6 broke off now and then: G05, low in the west, and G08,
  17 to 33 degrees up in the northeast, which also had the largest phase
  residuals, to 2 cm.

The site, by the owner's estimate: the antennas are 12 to 15 feet up and
1.5 to 3 m from a power pole with a transformer, just north of them;
its lines run north and south.  North is the best side for it, for GPS
satellites do not pass low in the north here.  But metal so near
reflects with delays too short to average out fast, and differently at
each antenna, so it does not cancel in a baseline between them.

## Height

The positions go to various timing receivers, so `result.json` gives
ellipsoidal height and ECEF as the primary values.  Mean sea level
height is given only with the geoid model it came from named.

Enter earth-centered X, Y and Z where the receiver takes them.  The two
heights differ by the geoid's height, tens of meters in places, and a
u-blox F9T's manual does not say which it wants.

A receiver takes the fixed position as its antenna's L1 phase center, for
all that u-blox names it the ARP: we found no setting for an offset.  For
a calibrated antenna CSRS-PPP gives the ARP, 6 to 7 cm lower on a
Pinwheel, 0.2 ns; for one that is not, nearly the phase center.

## RINEX writer

The `rinex` crate 0.24.0 was tried on a two-epoch GPS and GLONASS file.
Observation lines were right, but the `GLONASS SLOT / FRQ #` line lost
its label and ran into `END OF HEADER`.  The crate still read its own
file back, so a round trip through it proves nothing.  It also wrote no
`SYS / PHASE SHIFT` or `GLONASS COD/PHS/BIS` line.

We need one file type and few signals, so we write our own.  On the 55
minute trial log all 11167 values it shares with `convbin`'s file are
the same.  It differs in three ways:

- Only signals CSRS-PPP takes are written.
- A phase with its half cycle unresolved is left out, not flagged.
- The phase after such a one is flagged as a slip.
- So is every phase after more than 64.5 s without an epoch, where the
  receiver's count of lock stops and cannot show that lock was held.
- A clock reset is a slip for GLONASS only: phase and code step alike by
  whole milliseconds, which are whole cycles of the other carriers.

As `convbin` does, it drops a phase whose `cpStdev` is over 5 (0.02
cycles).  Epochs keep the receiver's own time, some milliseconds off
the whole second; CSRS-PPP took such a file, and used all its epochs but
the first and the last.

A 15 minute NEO-M8T log of GPS L1 agrees with `convbin` in the same way.
GLONASS and Galileo E5a output have been compared with nothing yet.

Raw logs and RINEX files hold the antenna's position, so none is
committed: the tests make their own data.

## Risks

- Single-frequency accuracy is unproven here: NRCan's page gives no
  figure.  Survey one antenna on two days before relying on 30 cm.
- Wrong half-cycle handling corrupts phase without any error: write
  phase only when `trkStat` says it is valid.
- Height datum.  CSRS-PPP gives ellipsoidal height; a timing receiver
  may want mean sea level by its own geoid model.  A mistake costs up to
  3 ns a meter, and one height taken for the other is tens of meters.
- Two days on one antenna, or its L1 + L2 against its L1 + L5, share the
  antenna, its reflectors, the tool and the frame, and can agree and be
  wrong; GPS reflections repeat each day.  A check from outside: a public
  reference station's file, cut to our signals, through CSRS-PPP and
  `import`, against its published position.
- The 95 % intervals leave out what does not average: the antenna's phase
  center and nearby metal.  Allow a few centimeters more.
- A result belongs to one antenna in one place.  Moving it voids it.  The
  ground moves too, centimeters a year in ITRF: survey again in a few
  years.
- The survey receiver must not be one that serves time.

## gps-wire

`ublox-ubx` 0.5.0 has what the F9T and the M8T need: `RXM-RAWX` with
names for its `sigId`s and the GLONASS channel, `MON-VER`, `CFG-VALSET` /
`CFG-VALGET`, `CFG-RATE` and `CFG-MSG`.  It is GPL-3.0-only.

Checked on a 55 minute F9T log, 2026-12-29: its pseudoranges and phases
agree with `convbin`'s RINEX to the last digit written.  Its `CFG-VALSET` and
`CFG-VALGET` work on the F9T: `capture` reads every setting back.  Its
`CFG-RATE` and `CFG-MSG` work on the M8T, which acknowledges them.

## Baseline

The pinwheel from the ANN-MB2, 1.6 m away, 2026-12-29 to 31: two sessions,
each with its own day of both antennas, agree within 2 mm, and their pieces
within 1.6 cm of each whole.  CSRS-PPP's own L1 result is 6 cm from it
horizontally and 36 cm higher.  The ANN-MB2's L1 alone is 32 cm higher than
its two bands, so that is the processing's error, not the antenna's.  The
two receivers have not been compared on one antenna.

## Open

- Bands of the NovAtel and the Taoglas.
- The geoid model for mean sea level height, and what each timing
  receiver expects.
- CSRS-PPP limits on RINEX version and duration: not on its form.
