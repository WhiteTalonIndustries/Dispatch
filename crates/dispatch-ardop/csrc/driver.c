/* SPDX-License-Identifier: GPL-3.0-or-later
 *
 * One ARDOP station: received audio and commands go in; frames to transmit and events come out.
 * Nothing here touches a device or a clock. src/lib.rs is the only caller.
 */
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "codec/frame.h"
#include "codec/locator.h"
#include "codec/stationid.h"
#include "link/link.h"
#include "modem/busy.h"
#include "modem/demodulate.h"
#include "modem/modulate.h"

#define MAX_ACTIONS 8
#define MAX_EVENTS 8
#define QUEUE 64
/* Identify at least this often in a contact (the rule is 10 minutes), as ardopcf does. */
#define ID_EVERY ARDOP_MS_TO_SAMPLES(9 * 60 * 1000)
/* An ID frame with its leader is under 2 s. */
#define TX_MAX (ARDOP_MOD_MAX_SAMPLES + 24000)

enum { EV_HOST = 1, EV_DATA, EV_LEADER, EV_FRAME, EV_BAD };

typedef struct {
	int32_t kind;
	int32_t frame_type; /* EV_FRAME, EV_BAD */
	int32_t quality;    /* EV_FRAME */
	int32_t sn;         /* EV_LEADER, EV_FRAME */
	float offset_hz;    /* EV_LEADER */
	uint32_t len;
	uint8_t data[ARDOP_DEMOD_MAX_PAYLOAD];
} da_event;

typedef struct {
	ardop_demod demod;
	ardop_link link;
	ardop_rs rs;
	ardop_mod mod;
	uint8_t tx_queue[65536];
	uint8_t types[256];
	int16_t tx[TX_MAX];
	size_t tx_len;      /* samples waiting to be sent; 0: none */
	int tx_type;
	uint64_t id_from;   /* when we first transmitted since our last ID; 0: not yet */
	uint64_t id_every;
	int last_sn;
	da_event q[QUEUE];
	size_t q_head, q_len;
	uint32_t lost;      /* events dropped because nobody read them */
	ardop_busy_detector busy;
	float busy_w[513];
	int16_t busy_x[ARDOP_BUSY_WINDOW];
	size_t busy_n;
	bool is_busy;
} da_station;

static da_event *push(da_station *s, int kind, const void *data, size_t len)
{
	if (s->q_len == QUEUE) {
		s->lost++;
		return NULL;
	}
	da_event *e = &s->q[(s->q_head + s->q_len++) % QUEUE];
	memset(e, 0, offsetof(da_event, data));
	e->kind = kind;
	if (len > sizeof e->data)
		len = sizeof e->data;
	if (len > 0)
		memcpy(e->data, data, len);
	e->len = (uint32_t)len;
	return e;
}

/* Our ID as samples at the start of s->tx: the core only identifies when a contact ends. */
static size_t id_samples(da_station *s)
{
	uint8_t f[18] = {ARDOP_FT_ID, ARDOP_FT_ID ^ 0xFF};
	const ardop_stationid *me = s->link.local.str[0] ? &s->link.local : &s->link.mycall;
	if (!ardop_stationid_to_buffer(me, &f[2]))
		return 0;
	memcpy(&f[8], ardop_locator_as_bytes(&s->link.grid)->b, ARDOP_PACKED6_SIZE);
	if (ardop_rs_append(&s->rs, &f[2], 12, 4) != 0
	    || !ardop_mod_begin(&s->mod, ARDOP_FT_ID, f, sizeof f, s->link.leader_ms, s->tx, 24000))
		return 0;
	return s->mod.frame_len;
}

static bool sending_side(const da_station *s)
{
	return s->link.state == ARDOP_LINK_ISS || s->link.state == ARDOP_LINK_IDLE;
}

static bool id_due(const da_station *s, uint64_t now)
{
	return s->id_from && now - s->id_from > s->id_every;
}

static void send(da_station *s, const ardop_action *a, uint64_t now)
{
	size_t n = 0;
	ardop_mod_init(&s->mod, 100);
	s->tx_len = 0;
	/* only the side whose turn it is may put an ID in front of its frame */
	if (id_due(s, now) && sending_side(s))
		n = id_samples(s);
	if (!ardop_mod_begin(&s->mod, a->frame_type, a->data, a->data_len, a->leader_ms,
			     s->tx + n, ARDOP_MOD_MAX_SAMPLES))
		return;
	s->tx_len = n + s->mod.frame_len;
	s->tx_type = a->frame_type;
	if (a->frame_type == ARDOP_FT_ID)
		s->id_from = 0;
	else if (n > 0 || s->id_from == 0)
		s->id_from = now;
}

static void step(da_station *s, const ardop_link_input *in, uint64_t now)
{
	ardop_action a[MAX_ACTIONS];
	size_t n = ardop_link_step(&s->link, in, now, a, MAX_ACTIONS);
	for (size_t i = 0; i < n; i++) {
		switch (a[i].kind) {
		case ARDOP_ACT_SEND_FRAME:
			send(s, &a[i], now);
			break;
		case ARDOP_ACT_NOTIFY_HOST:
			push(s, EV_HOST, a[i].data, a[i].data_len);
			break;
		case ARDOP_ACT_DELIVER_DATA:
			push(s, EV_DATA, a[i].data, a[i].data_len);
			break;
		case ARDOP_ACT_SET_TIMER: /* da_timer is called all the time */
			break;
		}
	}
}

da_station *da_new(const char *call, const char *grid)
{
	static const int rs_lens[] = {2, 4, 8, 16, 32, 36, 50, 64};
	da_station *s = calloc(1, sizeof *s);
	if (!s)
		return NULL;
	ardop_link_init(&s->link);
	if (!ardop_rs_init(&s->rs, rs_lens, 8)
	    || ardop_stationid_from_str(call, &s->link.mycall) != ARDOP_STATIONID_OK
	    || ardop_locator_from_str(grid, &s->link.grid) != ARDOP_LOCATOR_OK) {
		free(s);
		return NULL;
	}
	s->id_every = ID_EVERY;
	s->link.rs = &s->rs;
	s->link.tx_data = s->tx_queue;
	s->link.tx_cap = sizeof s->tx_queue;
	s->link.bw_setting = ARDOP_ARQ_BW_500_MAX;
	ardop_demod_init(&s->demod, 100, 5);
	s->demod.rs = &s->rs;
	int n = 0;
	for (int b = 0; b < 256; b++)
		if (ardop_frame_spec_for((uint8_t)b))
			s->types[n++] = (uint8_t)b;
	s->demod.ft_ctx.valid_types = s->types;
	s->demod.ft_ctx.valid_len = n;
	ardop_busy_window(s->busy_w);
	ardop_busy_clear(&s->busy, 0);
	return s;
}

void da_free(da_station *s)
{
	free(s);
}

/* bw: 200, 500, 1000 or 2000, the most we accept or ask for */
void da_config(da_station *s, int bw, bool listen, int idle_timeout_s)
{
	s->link.bw_setting = bw <= 200    ? ARDOP_ARQ_BW_200_MAX
			     : bw <= 500  ? ARDOP_ARQ_BW_500_MAX
			     : bw <= 1000 ? ARDOP_ARQ_BW_1000_MAX
					  : ARDOP_ARQ_BW_2000_MAX;
	s->link.listening = listen;
	s->link.enable_ping_ack = listen;
	s->link.idle_timeout = idle_timeout_s;
}

static void hear_busy(da_station *s, const int16_t *x, size_t n, uint64_t now)
{
	static const int hz[4] = {200, 500, 1000, 2000};
	while (n > 0) {
		size_t k = ARDOP_BUSY_WINDOW - s->busy_n;
		if (k > n)
			k = n;
		memcpy(s->busy_x + s->busy_n, x, k * sizeof *x);
		s->busy_n += k;
		x += k;
		n -= k;
		if (s->busy_n == ARDOP_BUSY_WINDOW) {
			int i = (int)s->link.bw_setting & 3;
			s->busy_n = 0;
			s->is_busy = ardop_busy_analyze(&s->busy, s->busy_w, s->busy_x, hz[i],
							(ardop_bandwidth)i, 100, 5,
							(uint32_t)(now / 12));
		}
	}
}

/* 12 kHz samples; `now` counts samples since the start, at the end of these */
void da_rx(da_station *s, const int16_t *x, size_t n, uint64_t now)
{
	ardop_event ev[MAX_EVENTS];
	if (s->link.state == ARDOP_LINK_DISC)
		hear_busy(s, x, n, now);
	ardop_frametype_decode_ctx *c = &s->demod.ft_ctx;
	bool up = s->link.state != ARDOP_LINK_DISC;
	c->session_id = up ? s->link.session_id : 0xFF;
	c->pending = up && s->link.pending;
	c->arq_connected = up && !s->link.pending;
	c->last_arq_session_id = s->link.last_session_id;
	size_t ne = ardop_demod_push(&s->demod, x, n, now, ev, MAX_EVENTS);
	for (size_t i = 0; i < ne; i++) {
		da_event *e;
		if (ev[i].kind == ARDOP_EV_LEADER_DETECTED) {
			s->last_sn = ev[i].sn;
			e = push(s, EV_LEADER, NULL, 0);
			if (e) {
				e->sn = ev[i].sn;
				e->offset_hz = ev[i].offset_hz;
			}
			continue;
		}
		bool good = ev[i].kind == ARDOP_EV_FRAME_DECODED;
		e = push(s, good ? EV_FRAME : EV_BAD, good ? ev[i].data : NULL,
			 good && ev[i].data_len > 0 ? (size_t)ev[i].data_len : 0);
		if (e) {
			e->frame_type = ev[i].frame_type;
			e->quality = ev[i].quality;
			e->sn = s->last_sn;
		}
		if (ev[i].foreign)
			continue; /* somebody else's contact */
		ardop_link_input in = {0};
		in.kind = ARDOP_IN_RX;
		in.as.rx = ev[i];
		step(s, &in, now);
	}
}

void da_timer(da_station *s, uint64_t now)
{
	ardop_link_input in = {0};
	/* only receiving for so long: take a turn at sending, to identify */
	if (id_due(s, now) && s->link.state == ARDOP_LINK_IRS_DATA)
		s->link.break_pending = true;
	in.kind = ARDOP_IN_NONE;
	step(s, &in, now);
}

/* A host command (ardop_host_cmd_kind); false if the target callsign isn't valid. */
bool da_command(da_station *s, int kind, const char *target, const uint8_t *data, size_t len,
		int arg, uint64_t now)
{
	ardop_link_input in = {0};
	in.kind = ARDOP_IN_HOST;
	in.as.host.kind = (ardop_host_cmd_kind)kind;
	in.as.host.bandwidth = ARDOP_ARQ_BW_UNDEFINED;
	in.as.host.data = data;
	in.as.host.data_len = len;
	in.as.host.arg = arg;
	if (target && ardop_stationid_from_str(target, &in.as.host.target) != ARDOP_STATIONID_OK)
		return false;
	step(s, &in, now);
	return true;
}

/* The frame to transmit now (valid until the next call that takes `now`), or 0 samples. */
size_t da_tx(da_station *s, const int16_t **x, int *frame_type)
{
	*x = s->tx;
	*frame_type = s->tx_type;
	return s->tx_len;
}

/* The frame from da_tx was sent (or cut off); its reply is waited for from `now`. */
void da_tx_done(da_station *s, uint64_t now)
{
	ardop_link_input in = {0};
	s->tx_len = 0;
	in.kind = ARDOP_IN_TX_DONE;
	step(s, &in, now);
}

bool da_next(da_station *s, da_event *out)
{
	if (s->q_len == 0)
		return false;
	const da_event *e = &s->q[s->q_head];
	memcpy(out, e, offsetof(da_event, data) + e->len);
	s->q_head = (s->q_head + 1) % QUEUE;
	s->q_len--;
	return true;
}

int da_state(const da_station *s)
{
	return (int)s->link.state;
}

size_t da_buffer(const da_station *s)
{
	return s->link.tx_len;
}

size_t da_room(const da_station *s)
{
	return s->link.tx_cap - s->link.tx_len;
}

int da_bandwidth(const da_station *s)
{
	return s->link.session_bw;
}

bool da_busy(const da_station *s)
{
	return s->is_busy;
}

uint32_t da_lost(const da_station *s)
{
	return s->lost;
}

const char *da_frame_name(int frame_type)
{
	const ardop_frame_spec *f = ardop_frame_spec_for((uint8_t)frame_type);
	return f ? f->name : "?";
}

/* For the tests: identify after this many samples. */
void da_id_every(da_station *s, uint64_t samples)
{
	s->id_every = samples;
}
