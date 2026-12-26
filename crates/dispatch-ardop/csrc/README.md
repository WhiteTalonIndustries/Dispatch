The directories `common`, `codec`, `modem` and `link` are the core of ardopb
(https://github.com/rfb/ardopb, commit 1f6d15b96da42c821d3c5988485cc48bb84c5a00), with the changes below:
a rebuild of ardopcf, which descends from the original ARDOP. They are under the MIT licence in
`../LICENSE-ardop`. `driver.c` is Dispatch's own: it joins the parts into one station.

Changes, each marked "Dispatch" in the source:

- `modem/demodulate`: frames are matched against our own session, as ardopcf does. ardopb takes every
  frame it recognises, so another contact's DISC or ACK could end or damage ours. Frames of other
  sessions are reported, marked `foreign`, and not given to the link.
- `link/link.c`: what a lost frame left unanswered is answered again: a repeated ConReq, ConAck or
  BREAK, and a sender that missed our BREAK. While hanging up, everything received is answered with
  DISC, and hanging up begins with the answer to the next frame, so that it does not collide. An IDLE completes a change of sender as well as data does. The type last acknowledged is forgotten when the sending side changes, and nothing is left
  over from one contact to the next.
- `common/mustuse.h`: made acceptable to Microsoft's compiler.
