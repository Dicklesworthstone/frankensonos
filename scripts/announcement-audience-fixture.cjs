// Synthetic authoritative identities shared by the announcement client tests.
'use strict';
const { createHash } = require('node:crypto');
const digest = value => createHash('sha256').update(JSON.stringify(value)).digest('hex');

function resolution(zones, target, { players = {}, revisionSalt = '' } = {}) {
  const group = zones.find(zone => zone.members.some(name => `${name}@${zone.household}` === target));
  if (!group) throw new Error('Unknown synthetic announcement target: ' + target);
  const player = name => players[`${name}@${group.household}`]
    || `RINCON_SYNTH_${digest([group.household, name]).slice(0, 16)}`;
  const members = [...group.members].sort().map(room => ({ room, household: group.household,
    player: player(room), coordinator: player(group.coordinator_room) }));
  const rooms = members.filter(room => `${room.room}@${room.household}` === target);
  const groups = [{ household: group.household, coordinator: player(group.coordinator_room),
    coordinator_room: group.coordinator_room, members }];
  return { target, matched: 'room', revision: digest([target, rooms, groups, revisionSalt]), rooms, groups };
}

function revisions(zones, targets) {
  return Object.fromEntries(targets.map(target => [target, resolution(zones, target).revision]));
}

module.exports = { resolution, revisions };
