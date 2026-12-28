//! Digital tax stamps travel with the units on which they were applied (CD 42/2018 Arts. 2–3).
use super::{Books, Pending, StampRange, destination, moves_goods};
use crate::items::{LotLine, Place};
use crate::validate::parse_date;
use rust_decimal::Decimal;
use std::collections::HashMap;
use time::Date;
use uuid::Uuid;

struct Leg {
    order: (Date, u8, Uuid),
    from: Vec<Place>,
    to: Option<Place>,
    quantity: Decimal,
    market: bool,
}

fn parts(lines: &[LotLine], qty: Decimal) -> impl Iterator<Item = LotLine> + '_ {
    let rest = qty.abs() - lines.iter().map(|l| l.quantity).sum::<Decimal>();
    lines.iter().cloned().chain((rest > Decimal::ZERO).then(|| LotLine { quantity: rest, ..Default::default() }))
}

// The source of a unit not yet put on the market. None means it has already been counted.
// The transfer itself holds the units in transit, and the original invoice holds units sold.
type Units = Vec<(Option<Uuid>, Decimal)>;

fn take(places: &mut HashMap<Place, Units>, from: &[Place], mut quantity: Decimal, market: bool) -> Units {
    let mut out = Vec::new();
    // In a shared bin a release starts with uncounted units. A non-market move
    // starts with counted units, so it leaves no unsupported cover behind.
    for counted in [!market, market] {
        for place in from {
            let Some(pool) = places.get_mut(place) else { continue };
            for (origin, qty) in pool.iter_mut().filter(|(id, _)| id.is_none() == counted) {
                if quantity.is_zero() {
                    break;
                }
                let n = quantity.min(*qty);
                out.push((*origin, n));
                *qty -= n;
                quantity -= n;
            }
            pool.retain(|(_, qty)| *qty > Decimal::ZERO);
            if quantity.is_zero() {
                return out;
            }
        }
    }
    out.push((Some(Uuid::nil()), quantity));
    out
}

/// The shortfall if this document were issued. A stamp range naming a receipt
/// cannot be spent against another receipt of the same item.
pub(super) fn shortage(
    books: &Books,
    item: Uuid,
    ranges: &[(Uuid, StampRange)],
    pending: Option<(Uuid, &Pending<'_>)>,
) -> Decimal {
    let main = books.main();
    let mut legs = Vec::new();
    for m in books.movements.iter().filter(|m| m.item_id == item && m.data.kind != "value") {
        let d = &m.data;
        let Some(day) = parse_date(&d.date) else { continue };
        let loc = d.location_id.unwrap_or(main);
        let moved = d.kind == "move";
        for l in parts(&d.lots, d.quantity) {
            let from = (moved || d.quantity < Decimal::ZERO).then(|| (loc, l.bin.clone(), l.lot.clone()));
            let to = (d.quantity > Decimal::ZERO).then(|| (loc, if moved { d.to_bin.clone() } else { l.bin }, l.lot));
            legs.push(Leg {
                order: (day, if from.is_none() { 0 } else { 1 }, m.id),
                from: from.into_iter().collect(),
                to,
                quantity: l.quantity,
                market: false,
            });
        }
    }
    let transfer = match pending {
        Some((id, Pending::Transfer(d))) => Some((id, *d)),
        _ => None,
    };
    let transfers = books.transfers.iter().filter(|t| matches!(t.status.as_str(), "sent" | "received"));
    for (id, d) in transfers.map(|t| (t.id, &t.doc)).chain(transfer) {
        let Some(sent) = d.sent_date.as_deref().and_then(parse_date) else { continue };
        let (from, to) = (d.input.from_location_id, d.input.to_location_id);
        let market = books.zone(from).is_some() && books.zone(to).is_none();
        for line in d.input.lines.iter().filter(|l| l.item_id == item) {
            for l in parts(&line.lots, line.quantity) {
                let transit = (id, line.to_bin.clone(), l.lot.clone());
                legs.push(Leg {
                    order: (sent, 1, id),
                    from: vec![(from, l.bin, l.lot.clone())],
                    to: Some(transit.clone()),
                    quantity: l.quantity,
                    market,
                });
                if let Some(day) = d.received_date.as_deref().and_then(parse_date) {
                    legs.push(Leg {
                        order: (day, 1, id),
                        from: vec![transit],
                        to: Some((to, line.to_bin.clone(), l.lot)),
                        quantity: l.quantity,
                        market: false,
                    });
                }
            }
        }
    }
    let invoice = match pending {
        Some((_, Pending::Invoice(s))) => Some(*s),
        _ => None,
    };
    let sent = crate::invoices::dispatches(&books.invoices);
    for s in books.invoices.iter().chain(invoice).filter(|s| moves_goods(s)) {
        let doc = &s.doc.input;
        // The day the goods physically left, as every excise event dates a sale (`stock_release_date`).
        let Some(day) = parse_date(crate::invoices::stock_day(s)) else { continue };
        let loc = doc.location_id.unwrap_or(main);
        let returned = s.kind == "credit_note";
        let sales = crate::invoices::credits::references(s).into_iter().map(|id| sent.get(&id).copied().unwrap_or(id));
        let sales: Vec<Uuid> = sales.collect();
        for line in doc.lines.iter().filter(|l| l.item_id == Some(item)) {
            for l in parts(&line.lots, line.quantity) {
                let at = (loc, l.bin, l.lot.clone());
                let (from, to) = if returned {
                    // A combined credit can return units of a second invoice. Only draw
                    // from the named sales and the same batch or serial, once per unit.
                    (sales.iter().map(|id| (*id, None, l.lot.clone())).collect(), Some(at))
                } else {
                    (vec![at], Some((s.id, None, l.lot)))
                };
                legs.push(Leg {
                    order: (day, if returned { 3 } else { 2 }, s.id),
                    from,
                    to,
                    quantity: l.quantity,
                    market: !returned && destination(books, s).is_none(),
                });
            }
        }
    }
    legs.sort_by_key(|e| e.order);
    let mut places: HashMap<Place, Units> = HashMap::new();
    let mut stamps: Vec<_> =
        ranges.iter().filter(|(_, r)| r.item_id == item).filter_map(|(_, r)| Some((parse_date(&r.date)?, r))).collect();
    stamps.sort_by_key(|s| s.0);
    let mut stamps = stamps.into_iter().peekable();
    let mut available = HashMap::<Option<Uuid>, Decimal>::new();
    let mut short = Decimal::ZERO;
    for e in legs {
        let units = if e.from.is_empty() {
            vec![(Some(e.order.2), e.quantity)]
        } else {
            take(&mut places, &e.from, e.quantity, e.market)
        };
        if e.market {
            // The mark must already be on the goods. A range applied later
            // cannot cover an earlier release, even when it names this receipt.
            while let Some((_, r)) = stamps.next_if(|(day, _)| *day <= e.order.0) {
                *available.entry(r.movement_id).or_default() += r.quantity;
            }
            for &(origin, mut n) in &units {
                if origin.is_none() {
                    continue;
                }
                for batch in [origin, None] {
                    let balance = available.entry(batch).or_default();
                    let used = n.min(*balance);
                    *balance -= used;
                    n -= used;
                }
                short += n;
            }
        }
        if let Some(to) = e.to {
            let pool = places.entry(to).or_default();
            if e.market {
                pool.push((None, e.quantity));
            } else {
                pool.extend(units);
            }
        }
    }
    short
}
