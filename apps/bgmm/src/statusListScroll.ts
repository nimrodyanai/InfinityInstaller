/**
 * Keep the install status list still while the user reads it.
 * Follow the live row only when that row is already on screen.
 */

export interface ScrollBox {
  top: number;
  bottom: number;
}

export interface ListScrollMetrics {
  scrollTop: number;
  clientHeight: number;
  scrollHeight: number;
}

/** True when the live status row intersects the list viewport. */
export function isLiveRowVisible(
  list: ScrollBox,
  row: ScrollBox,
  slackPx = 2,
): boolean {
  return row.bottom > list.top + slackPx && row.top < list.bottom - slackPx;
}

/**
 * Next list scrollTop that brings `row` fully into view with the smallest move.
 * Returns the current scrollTop when the row is already fully visible.
 */
export function nextScrollTopToRevealRow(
  list: ScrollBox,
  row: ScrollBox,
  metrics: ListScrollMetrics,
): number {
  let next = metrics.scrollTop;
  if (row.top < list.top) {
    next -= list.top - row.top;
  } else if (row.bottom > list.bottom) {
    next += row.bottom - list.bottom;
  }
  const maxScroll = Math.max(0, metrics.scrollHeight - metrics.clientHeight);
  return Math.max(0, Math.min(maxScroll, next));
}

/**
 * Apply follow only when the user is already watching the live row.
 * A user who scrolled away keeps their place, including when updates would
 * otherwise yank the list back to the top.
 */
export function followLiveStatusScroll(args: {
  following: boolean;
  list: ScrollBox;
  row: ScrollBox;
  metrics: ListScrollMetrics;
}): { following: boolean; scrollTop: number } {
  if (!args.following) {
    return { following: false, scrollTop: args.metrics.scrollTop };
  }
  return {
    following: true,
    scrollTop: nextScrollTopToRevealRow(args.list, args.row, args.metrics),
  };
}
