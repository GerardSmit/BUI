/* DMA_BUF images a window host composites itself (image.h, BKCutout).
 *
 * SPDX-License-Identifier: GPL-2.0-or-later */

#include <math.h>
#include <string.h>

#include "image.h"
#include "kit_intern.h"

#define MAX_PASSES (BK_MAX_DIRTY + 1)

static struct {
  BKContext *ctx;
  int passes[MAX_PASSES][4];
  int npasses;
  BKCutout drawn[BK_MAX_CUTOUTS];
  int ndrawn;
} P;

void bk_cutout_enable(BKContext *ctx, int grid)
{
  ctx->cutout_grid = BK_MAX(0, grid);
  if (!ctx->cutout_grid) {
    ctx->ncutouts = 0;
  }
}

void bk_cutout_pass_begin(BKContext *ctx, int x0, int y0, int x1, int y1)
{
  if (P.ctx != ctx) {
    P.ctx = ctx;
    P.npasses = 0;
    P.ndrawn = 0;
  }
  if (P.npasses < MAX_PASSES) {
    const int r[4] = {x0, y0, x1, y1};
    memcpy(P.passes[P.npasses++], r, sizeof(r));
  }
}

static int snap(float v, int grid)
{
  return (int)lroundf(v / (float)grid) * grid;
}

static void box_union(int a[4], const int b[4])
{
  a[0] = BK_MIN(a[0], b[0]);
  a[1] = BK_MIN(a[1], b[1]);
  a[2] = BK_MAX(a[2], b[2]);
  a[3] = BK_MAX(a[3], b[3]);
}

static BKCutout *find(BKCutout *list, int n, uint64_t id)
{
  for (int i = 0; i < n; i++) {
    if (list[i].id == id) {
      return &list[i];
    }
  }
  return NULL;
}

bool bk_cutout_draw(const BKImBuf *ib, const float dst[4], const float src[4])
{
  BKContext *ctx = P.ctx;
  uint64_t id = 0;
  if (!ctx || ctx->cutout_grid <= 0 || bk_draw.r != ctx->raster || !imb_is_dmabuf(ib) ||
      BK_imbuf_memory_state(ib) == BUI_MEMORY_UNSUPPORTED || !imb_memory(ib, 0, &id))
  {
    return false;
  }
  const int grid = ctx->cutout_grid, *clip = bk_draw.clip;
  const int box[4] = {snap(fmaxf(dst[0], (float)clip[0]), grid),
                      snap(fmaxf(dst[1], (float)clip[1]), grid),
                      snap(fminf(dst[0] + dst[2], (float)clip[2]), grid),
                      snap(fminf(dst[1] + dst[3], (float)clip[3]), grid)};
  if (box[2] <= box[0] || box[3] <= box[1]) {
    return true;
  }
  BUI_raster_clear(bk_draw.r, box[0], box[1], box[2] - box[0], box[3] - box[1]);
  BKCutout *c = find(P.drawn, P.ndrawn, id);
  if (c) {
    box_union(c->box, box);
    return true;
  }
  if (P.ndrawn == BK_MAX_CUTOUTS) {
    return true;
  }
  c = &P.drawn[P.ndrawn++];
  memset(c, 0, sizeof(*c));
  c->id = id;
  c->ib = ib;
  c->drawn = true;
  c->memory = imb_memory_index(ib);
  c->key = ib->key;
  memcpy(c->box, box, sizeof(box));
  memcpy(c->dst, dst, sizeof(c->dst));
  if (src) {
    memcpy(c->src, src, sizeof(c->src));
  }
  else {
    const float all[4] = {0.0f, 0.0f, (float)ib->x, (float)ib->y};
    memcpy(c->src, all, sizeof(all));
  }
  return true;
}

static bool redrawn(const int box[4])
{
  for (int i = 0; i < P.npasses; i++) {
    const int *p = P.passes[i];
    if (box[0] >= p[0] && box[1] >= p[1] && box[2] <= p[2] && box[3] <= p[3]) {
      return true;
    }
  }
  return false;
}

void bk_cutout_render_end(BKContext *ctx, bool full)
{
  if (P.ctx != ctx) {
    P.npasses = P.ndrawn = 0;
  }
  if (ctx->cutout_grid > 0) {
    BKCutout next[BK_MAX_CUTOUTS];
    int n = 0;
    for (int i = 0; i < ctx->ncutouts; i++) {
      BKCutout old = ctx->cutouts[i];
      BKCutout *d = find(P.drawn, P.ndrawn, old.id);
      if (d && !full && !redrawn(old.box) && !memcmp(d->dst, old.dst, sizeof(old.dst))) {
        box_union(d->box, old.box);
      }
      if (!d && !full && !redrawn(old.box)) {
        old.ib = NULL;
        old.drawn = false;
        next[n++] = old;
      }
    }
    for (int i = 0; i < P.ndrawn && n < BK_MAX_CUTOUTS; i++) {
      next[n++] = P.drawn[i];
    }
    memcpy(ctx->cutouts, next, sizeof(BKCutout) * (size_t)n);
    ctx->ncutouts = n;
  }
  P.ctx = NULL;
  P.npasses = P.ndrawn = 0;
}

bool bk_cutout_changed(BKContext *ctx, const BKImBuf *ib)
{
  uint64_t id = 0;
  BKCutout *c = imb_memory(ib, 0, &id) ? find(ctx->cutouts, ctx->ncutouts, id) : NULL;
  if (!c) {
    return false;
  }
  c->ib = ib;
  c->drawn = true;
  c->memory = imb_memory_index(ib);
  c->key = ib->key;
  bk_ctx_request(ctx);
  return true;
}

const BKCutout *bk_cutouts(const BKContext *ctx, int *r_count)
{
  *r_count = ctx->ncutouts;
  return ctx->cutouts;
}
