use super::*;
use std::collections::BTreeMap;

const SIZE: usize = 12;

// One request per second, no burst. All clients belong to the same /24.
#[derive(Default)]
struct Model {
    // Rule and client -> (next request, expiry), in seconds.
    clients: BTreeMap<(usize, u8), (u128, u128)>,
    shared: BTreeMap<usize, u128>,
}

impl Model {
    fn held(&self, rule: usize) -> usize {
        self.clients.keys().filter(|&&(id, _)| id == rule).count()
    }

    fn take(&mut self, rules: &[usize], ip: u8, now: u128) -> Result<(), u64> {
        let mut refused = false;
        for &id in rules {
            if let Some((next, expires)) = self.clients.get_mut(&(id, ip)) {
                if *next > now {
                    *expires = now + 2;
                    refused = true;
                }
            } else if self.shared.get(&id).is_some_and(|&next| next > now) {
                refused = true;
            }
        }
        if refused {
            return Err(1);
        }
        for &id in rules {
            let free = SIZE - self.clients.len();
            if self.clients.contains_key(&(id, ip)) || self.held(id) < free * 3 {
                self.clients.insert((id, ip), (now + 1, now + 1));
            } else {
                self.shared.insert(id, now + 1);
            }
        }
        Ok(())
    }
}

#[test]
fn random_requests_reloads_and_expiry_agree_with_a_recount() {
    let table = Table::new(SIZE);
    let mut model = Model::default();
    let make = || Rule::new(rate(1, 1, 0));
    let mut rules = [make(), make(), make(), make()];
    let mut ids = [0, 1, 2, 3];
    let mut retired = Vec::new();
    let mut now = 0;
    let mut seed = 57_u64;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        usize::try_from(seed >> 32).unwrap() % n
    };
    for step in 4..10_000 {
        let first = random(rules.len());
        match random(24) {
            0 => {
                now += 1;
                table.expire(now * SECOND);
                model.clients.retain(|_, &mut (_, end)| end > now);
            }
            1 => {
                // Keep an old revision to inspect until its last place goes.
                retired.push((rules[first].clone(), ids[first]));
                rules[first] = make();
                ids[first] = step;
            }
            _ => {
                let second = (first + 1 + random(3)) % rules.len();
                let client = u8::try_from(random(9)).unwrap();
                let count = 1 + random(2);
                let matches = [&rules[first], &rules[second]];
                let matched_ids = [ids[first], ids[second]];
                assert_eq!(
                    table.take(&matches[..count], ip(client), || now * SECOND, |_| {}),
                    model.take(&matched_ids[..count], client, now),
                    "step {step}"
                );
            }
        }
        let clients = &table.lock().clients;
        assert_eq!(clients.len(), model.clients.len(), "step {step}");
        let old = retired.iter().map(|(rule, id)| (rule, *id));
        for (rule, id) in rules.iter().zip(ids).chain(old) {
            let held = (0..9)
                .filter(|&i| clients.get(rule, rule.key(ip(i))).is_some())
                .count();
            assert_eq!(rule.places(), held, "step {step}, rule {id}");
            assert_eq!(held, model.held(id), "step {step}, rule {id}");
        }
        retired.retain(|(_, id)| model.held(*id) > 0);
    }
}

#[test]
fn a_long_retry_keeps_the_exact_deadline_even_at_the_highest_rate() {
    let mut clients = Clients::default();
    let now = u128::from(u64::MAX) * SECOND;
    for requests in [1, 3, 999_983, 1_000_000] {
        let rule = Rule::new(rate(requests, 1, 0));
        let key = rule.key(ip(1));
        let finish = advance(rule.rate(), 0, now).unwrap();
        let expires = finish.div_ceil(u128::from(requests));
        clients.set(&rule, key, finish, expires);
        assert_eq!(clients.get(&rule, key), Some(finish));
        let until = now + 3601 * SECOND;
        clients.keep_until(&rule, key, until);
        assert_eq!(rule.places(), 1);
        assert_eq!(clients.get(&rule, key), Some(finish));
        assert_eq!(clients.expire_one(until - 1), None);
        assert_eq!(clients.expire_one(until), Some(until));
        assert_eq!(rule.places(), 0);
    }
}
