---
name: csrs-ppp-upload
description: Submits a survey's RINEX file to NRCan's CSRS-PPP through the user's own logged-in Chrome. Use when the user asks to upload, submit or resubmit a survey, a .26O file or RINEX to CSRS-PPP, NRCan or "the Canadian service", such as "send the roof survey in" or "resubmit it with Final products".
---

# Submit a survey to CSRS-PPP

Needs browser tools that act in the user's Chrome.  Without them, say so,
give the settings below and the file's full path, and let the user submit.

A submission sends the antenna's position to NRCan under the user's
account.  Submit only the survey the user named, once.

## 1. Check the file

In the survey's directory `DIR`:

- `gps-survey check DIR` must report no problem the user has not accepted.
- `gps-survey rinex DIR` writes `DIR/survey.YYO` if it is missing or older
  than the raw logs.  The form takes only names that end in the year and
  `O`.
- Compare the time of last observation in its header with `date -u`:

| Data | Products needed | Submit from |
| --- | --- | --- |
| GPS L1+L2 | Ultra-rapid | 90 min after the end of the data's last hour |
| Galileo, so any L1+L5 survey | Rapid | 18 h after the end of the data's last UTC day |
| Any, for the best result | Final | 3 weeks after the data |

Too early, say when to submit and stop: Galileo data sent early are left
out, not refused.

## 2. Open the form

Open a new tab at
<https://webapp.csrs-scrs.nrcan-rncan.gc.ca/geod/tools-outils/ppp.php?locale=en>.
If it asks for a login, stop and ask the user to log in.  Never type, read
or ask for a password.

## 3. Fill it in

| Field | Setting |
| --- | --- |
| Processing mode | Static |
| Reference frame | the ITRF tab; `gps-survey import` refuses NAD83 |
| Contribute to passive control maintenance | **unticked**: ticked, it lets NRCan publish the position |
| Geodetic marker number | empty |
| OTL file | empty: the service has its own ocean loading |
| RINEX observation file | `DIR/survey.YYO` |
| Remove plots from PDF report | unticked |

Leave the email address as the account has it.

Set the file with the browser tools' file upload on the form's file input.
Do not click the button that opens the system's file dialog: the tools
cannot see or close it.  If the file cannot be set, ask the user to choose
it, and give its full path.

If the form does not match this table, stop, describe the difference and
ask.  Do not guess at a new option.

## 4. Submit

Read the form back: mode, frame, file name, and the passive control box
unticked.  Then press **Submit to PPP** once.  If the answer is unclear, do
not press it again: look for a confirmation, and ask the user if there is
none.  Report what the page says, word for word if it is an error.

## 5. Results

They come by email, as a link or an archive.  Do not open the user's mail
unless asked.  Once the user has the archive:

- Unpack it into `DIR/csrs/`, or `DIR/csrs/final/` and the like if that
  already holds results: never over them.
- Read `errors.txt`: it tells what was left out.
- Look at `DIR/result.json` first, as import overwrites it; copy it if it
  is to be kept.  Then `gps-survey import DIR DIR/csrs/survey.sum`.
