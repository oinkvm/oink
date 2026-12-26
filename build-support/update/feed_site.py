#!/usr/bin/env python3
"""Key-less platform snapshot merge. The deployment job holds the shared writer lock.

A candidate fences its platform revision; the final Git push fences the complete
state revision. Signing can run concurrently. No code is loaded from feed-state.
"""
import argparse
import base64
import copy
import os
from pathlib import Path
import re
import shutil
import tempfile
import xml.etree.ElementTree as ET
import appcast_visibility
import feed
import feed_v2

PLATFORMS = ('mac', 'windows')
SPARKLE = appcast_visibility.SPARKLE
OINK = appcast_visibility.OINK


def files(folder):
    result = {}
    for path in folder.rglob('*'):
        feed.require(not path.is_symlink(), 'site_symlink')
        if path.is_file():
            name = path.relative_to(folder).as_posix()
            feed.require(all(re.fullmatch('[A-Za-z0-9_.-]+', part) for part in path.relative_to(folder).parts), 'site_path')
            result[name] = path.read_bytes()
    return result


def state_info(state):
    reg = feed.registry(state)
    feed.require(type(reg['revision']) is int and reg['revision'] >= 0, 'state_revision')
    feed.require(set(reg['platforms']) == set(PLATFORMS), 'platform_state')
    for platform in PLATFORMS:
        slot = reg['platforms'][platform]
        feed.require(type(slot['enabled']) is bool and type(slot['revision']) is int and slot['revision'] >= 0, 'platform_state')
        if not slot['enabled']:
            feed.require(not slot['files'] and not files(state / 'site' / platform), 'disabled_feed_present')
    return reg


def appcast(raw, config, channel, verify_signature=True, *, allow_empty=False):
    # Sparkle 2.9.6 signs the exact XML bytes before this terminal comment.
    match = re.search(rb'<!-- sparkle-signatures:\nedSignature: ([A-Za-z0-9+/=]+)\nlength: ([0-9]+)\n-->\n\Z', raw)
    feed.require(match is not None and len(raw) <= feed.MAX_FEED, 'appcast_signature')
    content = raw[:match.start()]
    feed.require(int(match[2]) == len(content), 'appcast_length')
    if verify_signature:
        feed.verify(content, match[1].decode(), config['mac']['public_key'])
    feed.require(b'<!DOCTYPE' not in content and b'<!ENTITY' not in content, 'appcast_xml')
    root = ET.fromstring(content)
    feed.require(root.tag == 'rss', 'appcast_xml')
    entries = []
    for item in root.findall('./channel/item'):
        enclosure = item.find('enclosure')
        feed.require(enclosure is not None, 'appcast_package')
        build = item.findtext(f'{{{SPARKLE}}}version') or enclosure.get(f'{{{SPARKLE}}}version')
        version = item.findtext(f'{{{SPARKLE}}}shortVersionString') or enclosure.get(f'{{{SPARKLE}}}shortVersionString')
        feed.require(build and build.isdecimal() and 0 < int(build) < 2**31 and version, 'appcast_build')
        item_channel = item.findtext(f'{{{SPARKLE}}}channel')
        feed.require(item_channel in (None, 'beta') and (channel == 'beta' or item_channel is None), 'appcast_channel')
        feed.validate_notes(feed.loads(item.findtext(f'{{{OINK}}}releaseNotes', '').encode()))
        url, length = enclosure.get('url', ''), int(enclosure.get('length', '0'))
        prefix = f'https://github.com/{config["repository"]}/releases/download/'
        feed.require(url.startswith(prefix) and re.fullmatch(r'v[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+\.(zip|dmg)', url[len(prefix):]) and
                     0 < length <= feed.MAX_PACKAGE, 'asset')
        signature = enclosure.get(f'{{{SPARKLE}}}edSignature', '')
        sha256 = item.findtext(f'{{{OINK}}}sha256', '')
        feed.require(re.fullmatch('[0-9a-f]{64}', sha256), 'asset_digest')
        entry = {'build': int(build), 'version': version, 'url': url, 'length': length, 'sha256': sha256}
        entries.append(entry)
    feed.require((entries or allow_empty) and len({e['build'] for e in entries}) == len(entries), 'appcast_catalog')
    return entries


def verify_platform(state, platform, config, packages=False, signatures=True, verified_files=None):
    reg = state_info(state)
    slot = reg['platforms'][platform]
    if not slot['enabled']:
        return
    enabled = config['mac']['enabled'] if platform == 'mac' else bool(config['windows'])
    feed.require(enabled, 'enabled_platform_missing_trust')
    actual = {platform + '/' + name: feed.digest(raw) for name, raw in files(state / 'site' / platform).items()}
    feed.require(actual == slot['files'] and actual, 'platform_digest')
    v2 = {path for path in actual if feed_v2.PATH.fullmatch(path)}
    if platform == 'windows':
        manifests = {feed.relative(e['epoch'], c) for e in config['windows'] for c in e['channels']}
        for path in set(actual) - manifests - v2:
            match = re.fullmatch(r'windows/releases/([1-9][0-9]*)/release.json', path)
            feed.require(match is not None, 'windows_feed_path')
            raw = (state / 'site' / path).read_bytes()
            record = feed.loads(raw)
            feed.require(record['release']['build'] == int(match[1]) and
                         (state / 'records' / (feed.digest(raw) + '.json')).read_bytes() == raw, 'record_digest')
        feed.verify_site(state, config)
        if packages:
            feed.verify_packages(state, config)
            for epoch in config['windows']:
                # Beta-only (v2) records: same public asset/hash/signature checks.
                hashes = feed.registry(state)['feeds'][epoch['epoch']]['beta'].get('v2_records', [])
                feed.catalog(state, {'records': hashes}, config, epoch, 'beta')
    else:
        records = {path for path in actual if feed_v2.MAC_RECORD.fullmatch(path)}
        feed.require(set(slot['catalog']) == set(actual) - v2 - records, 'mac_catalog')
        archives = {'mac/' + name: feed.digest(raw) for name, raw in files(state / 'records/mac').items()}
        feed.require(archives == slot.get('archives', {}) and set(archives) <= set(slot['catalog']), 'appcast_archive')
        verified = set()
        for path, record in slot['catalog'].items():
            match = re.fullmatch(r'mac/v1/mac-2026-01/(x64/)?(stable|beta)/appcast.xml', path)
            feed.require(match and record['architecture'] == ('x64' if match[1] else 'arm64') and
                         record['developer_id_verified'] is True and record['notarized'] is True and
                         record['qualified_build'] == record['build'], 'mac_qualification')
            raw = (state / 'site' / path).read_bytes()
            full = (state / 'records' / path).read_bytes() if path in archives else raw
            entries = appcast(full, config, match[2], signatures and full not in verified and
                              feed.digest(full) != (verified_files or {}).get(path))
            verified.add(full)
            filtered = appcast_visibility.filtered_xml(full, slot.get('manual_checks', []))
            if filtered is None:
                feed.require(raw == full, 'v1_visibility')
            else:
                appcast(raw, config, match[2], signatures and raw not in verified, allow_empty=True)
                verified.add(raw)
                content = raw.rsplit(b'<!-- sparkle-signatures:', 1)[0]
                feed.require(content in (filtered, filtered + b'\n'), 'v1_visibility')
            latest = max(entries, key=lambda entry: entry['build'])
            feed.require(all(record[k] == v for k, v in latest.items()) and re.fullmatch('[0-9a-f]{64}', record['sha256']), 'mac_catalog')
    # v2 manifests carry their own sequences and expiry; always verify their
    # signatures (cheap) and that each signed catalog equals the snapshot records.
    feed_v2.verify_snapshot(state, platform, config)


def verify_all(state, packages=False, signatures=True, verified_mac_files=None):
    for platform in PLATFORMS:
        # An absent platform needs no keys and is never synthesized.
        if state_info(state)['platforms'][platform]['enabled']:
            verify_platform(state, platform, feed.trust(platform), packages, signatures, verified_mac_files if platform == 'mac' else None)


def candidate(state, platform, output, catalog=None):
    reg = feed.registry(state)
    slot = copy.deepcopy(reg['platforms'][platform])
    slot['enabled'] = True
    # Bound to each platform snapshot so a change can roll out sequentially
    # while the other platform and the rollback snapshot still verify.
    slot['manual_checks'] = sorted(feed.manual_check_builds())
    slot['files'] = {platform + '/' + name: feed.digest(raw) for name, raw in files(state / 'site' / platform).items()}
    if platform == 'mac':
        slot['archives'] = {'mac/' + name: feed.digest(raw) for name, raw in files(state / 'records/mac').items()}
        # Manifest renewal carries no new qualified ZIPs.
        slot['catalog'] = feed.read(catalog) if catalog else slot.get('catalog', {})
        previous = reg['platforms']['mac']
        for path, record in slot['catalog'].items():
            unchanged = (appcast_visibility.full_digest(slot, path) == appcast_visibility.full_digest(previous, path) and
                         record == previous.get('catalog', {}).get(path))
            feed.require(unchanged or str(record['qualified_build']) == os.environ.get('OINK_UPDATE_QUALIFIED_BUILD'), 'update_not_qualified')
        for path, digest in slot['files'].items():
            match = feed_v2.MAC_RECORD.fullmatch(path)
            feed.require(not match or digest == previous['files'].get(path) or
                         match[1] == os.environ.get('OINK_UPDATE_QUALIFIED_BUILD'), 'update_not_qualified')
    proposal = {'schema': 1, 'platform': platform, 'base_revision': slot['revision'], 'slot': slot,
                'v2': {path: s for path, s in reg.get('v2', {}).items() if path.startswith(platform + '/')}}
    output.mkdir(parents=True, exist_ok=False)
    shutil.copytree(state / 'site' / platform, output / 'site' / platform)
    if platform == 'windows':
        proposal['feeds'] = reg['feeds']
        shutil.copytree(state / 'records', output / 'records', ignore=shutil.ignore_patterns('mac'))
    elif slot['archives']:
        shutil.copytree(state / 'records/mac', output / 'records/mac')
    # Verify in an isolated state whose only enabled platform is this candidate.
    isolated = copy.deepcopy(reg)
    isolated['platforms'][platform] = slot
    other = next(p for p in PLATFORMS if p != platform)
    isolated['platforms'][other] = {'enabled': False, 'revision': 0, 'files': {}}
    feed.write(output / 'registry.json', isolated)
    verify_platform(output, platform, feed.trust(platform), packages=True, signatures=platform != 'mac')
    (output / 'registry.json').unlink()
    feed.write(output / 'candidate.json', proposal)


def merge(state, proposal_dir, output, expected_revision):
    reg = state_info(state)
    feed.require(reg['revision'] == expected_revision, 'state_cas')
    proposal = feed.read(proposal_dir / 'candidate.json')
    platform = proposal['platform']
    feed.require(proposal['schema'] == 1 and platform in PLATFORMS, 'candidate_platform')
    old, slot = reg['platforms'][platform], proposal['slot']
    feed.require(proposal['base_revision'] == old['revision'] == slot['revision'], 'platform_cas')
    feed.require(slot['enabled'] is True and slot['files'], 'implicit_delete')
    feed.require(slot.get('manual_checks', []) == sorted(feed.manual_check_builds()), 'visibility_changed')
    feed.require(set(old['files']).issubset(slot['files']), 'implicit_delete')
    feed.require(set(files(proposal_dir / 'site')) == set(slot['files']) and
                 all(path.startswith(platform + '/') for path in slot['files']), 'candidate_prefix')
    # Windows allocations are durable before signing; reject a superseded reservation.
    if platform == 'windows':
        for epoch, channels in proposal['feeds'].items():
            for channel, new in channels.items():
                current = reg['feeds'][epoch][channel]
                feed.require(new['last_allocated'] == current['last_allocated'] and new['records'] == current['records'] and
                             new.get('v2_records') == current.get('v2_records'), 'reservation_changed')
    feed.require(proposal['v2'] == {path: s for path, s in reg.get('v2', {}).items() if path.startswith(platform + '/')},
                 'reservation_changed')
    output.mkdir(parents=True, exist_ok=False)
    for directory in ('site', 'records'):
        # Git cannot retain an empty records directory. A Mac-only first
        # deployment has no Windows records yet, but deploy.commit copies the
        # complete snapshot including that directory.
        (output / directory).mkdir()
        for name, raw in files(state / directory).items():
            feed.write(output / directory / name, raw)
    for path, raw in files(proposal_dir / 'site').items():
        feed.write(output / 'site' / path, raw)
    if platform == 'windows':
        reg['feeds'] = proposal['feeds']
        for name, raw in files(proposal_dir / 'records').items():
            feed.require(re.fullmatch('[0-9a-f]{64}.json', name) and feed.digest(raw) == name[:-5], 'record_digest')
            feed.write(output / 'records' / name, raw)
        # Signed sequence must strictly increase whenever bytes change.
        for epoch, channels in reg['feeds'].items():
            for channel in channels:
                path = feed.relative(epoch, channel)
                if path in old['files'] and old['files'][path] != slot['files'][path]:
                    before = feed.loads(base64.b64decode(feed.read(state / 'site' / path)['payload']))
                    after = feed.loads(base64.b64decode(feed.read(output / 'site' / path)['payload']))
                    feed.require(after['sequence'] > before['sequence'], 'stale_candidate')
    else:
        for name, raw in files(proposal_dir / 'records/mac').items():
            feed.write(output / 'records/mac' / name, raw)
        for path, previous in old.get('catalog', {}).items():
            if appcast_visibility.full_digest(old, path) != appcast_visibility.full_digest(slot, path):
                feed.require(slot['catalog'][path]['build'] > previous['build'], 'stale_candidate')
    for path in proposal['v2']:
        if path in old['files'] and old['files'][path] != slot['files'][path]:
            feed.require(feed_v2.sequence((output / 'site' / path).read_bytes()) >
                         feed_v2.sequence((state / 'site' / path).read_bytes()), 'stale_candidate')
    slot['revision'] += 1
    reg['platforms'][platform] = slot
    reg['revision'] += 1
    feed.write(output / 'registry.json', reg)
    # The new Mac archive was verified by the signer. Its hash is bound into
    # the signed appcast. Verify that appcast once here, at the final write
    # boundary; untouched platforms and HTTPS readback need only exact digests.
    verify_all(output, packages=platform == 'windows', signatures=platform == 'mac',
               verified_mac_files=old['files'] if platform == 'mac' else None)
    feed.write(output / 'site/CNAME', b'updates.oink.hachiwii.com\n')
    feed.write(output / 'site/heartbeat.json', {'schema': 1, 'revision': reg['revision'],
               'checked_at': feed.iso(int(feed.dt.datetime.now(feed.dt.timezone.utc).timestamp()))})


def verify_public(state, platform=None, previous=None):
    if platform is None:
        verify_all(state, signatures=False)
    else:
        verify_platform(state, platform, feed.trust(platform), signatures=False)
    # The Pages host serves v1, v2 and the heartbeat; every other source
    # mirrors the identical v2 manifest bytes only.
    mirrors = [o + '/' for o in feed.sources(feed.trust(platform or 'windows')) if o + '/' != feed.BASE]
    if previous is not None:
        import readback
        expected = public_files(state, platform)
        before = public_files(previous, platform)
        readback.verify(expected, before)
        for base in mirrors:
            readback.verify({p: raw for p, raw in expected.items() if feed_v2.PATH.fullmatch(p)},
                            {p: raw for p, raw in before.items() if feed_v2.PATH.fullmatch(p)}, base=base)
        return
    for path, raw in files(state / 'site').items():
        if platform is not None and not path.startswith(platform + '/'):
            continue
        for base in [feed.BASE] + (mirrors if feed_v2.PATH.fullmatch(path) else []):
            feed.require(feed.download(base + path, max(feed.MAX_FEED, len(raw)), False, True) == raw, 'deployment_digest')
    verify_absent(state_info(state), PLATFORMS if platform is None else (platform,))


def absent_paths(reg, platforms=PLATFORMS):
    result = []
    for platform, epoch, filename in (('mac', 'mac-2026-01', 'appcast.xml'),
                                     ('windows', 'win-2026-01', 'manifest.json')):
        if platform not in platforms:
            continue
        slot = reg['platforms'][platform]
        channels = ('stable', 'beta', 'x64/stable', 'x64/beta') if platform == 'mac' else ('stable', 'beta')
        for channel in channels:
            path = f'{platform}/v1/{epoch}/{channel}/{filename}'
            # ARM can remain enabled while Intel is first introduced or rolled
            # back. Its missing channels are known absence in that snapshot too.
            if not slot['enabled'] or (platform == 'mac' and path not in slot['files']):
                result.append(path)
    return result


def public_files(state, platform=None):
    result = {path: raw for path, raw in files(state / 'site').items()
              if platform is None or path.startswith(platform + '/')}
    for path in absent_paths(state_info(state), PLATFORMS if platform is None else (platform,)):
        result[path] = None
    return result


def verify_absent(reg, platforms=PLATFORMS):
    # Share the snapshot's absence set with deployment and rollback convergence.
    import urllib.error
    for path in absent_paths(reg, platforms):
        try:
            feed.download(feed.BASE + path, feed.MAX_FEED, False, True)
        except urllib.error.HTTPError as error:
            try:
                feed.require(error.code == 404, 'disabled_feed_status')
            finally:
                error.close()
        else:
            raise ValueError('disabled_feed_present')


def initialize(output):
    """Prepare data locally; the user creates/pushes the data branch separately."""
    output.mkdir(parents=True, exist_ok=False)
    feed.write(output / 'registry.json', {
        'schema': 1, 'revision': 0,
        'platforms': {p: {'enabled': False, 'revision': 0, 'files': {}} for p in PLATFORMS},
        'feeds': {'win-2026-01': {c: {'records': [], 'last_allocated': 0, 'manifest_sha256': None}
                                 for c in ('stable', 'beta')}}})
    feed.write(output / 'site/CNAME', b'updates.oink.hachiwii.com\n')
    feed.write(output / 'site/index.html', b'<!doctype html><title>Oink updates</title><p>Oink update feeds.</p>\n')


def bootstrap(state, output):
    """Deploy only the original disabled landing site, before HTTPS readback works.

    Normal publication requires HTTPS readback before committing its state. This
    one-time landing deployment lets Pages provision the site without that
    dependency; it cannot replace a live feed or advance the data branch.
    """
    with tempfile.TemporaryDirectory() as temp:
        initial = Path(temp) / 'initial'
        initialize(initial)
        feed.require(feed.read(state / 'registry.json') == feed.read(initial / 'registry.json'),
                     'bootstrap_noninitial_state')
        feed.require(files(state / 'site') == files(initial / 'site') and not files(state / 'records'),
                     'bootstrap_noninitial_site')
        shutil.copytree(state / 'site', output)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('command', choices=['init', 'bootstrap', 'candidate', 'merge', 'verify', 'verify-public', 'enabled'])
    parser.add_argument('--platform', choices=PLATFORMS)
    parser.add_argument('--state', type=Path, default=Path('feed-state'))
    parser.add_argument('--candidate', type=Path, default=Path('candidate-state'))
    parser.add_argument('--output', type=Path, default=Path('next-state'))
    parser.add_argument('--catalog', type=Path)
    parser.add_argument('--revision', type=int)
    parser.add_argument('--require-catalog', action='store_true')
    parser.add_argument('--config-only', action='store_true')
    args = parser.parse_args()
    if args.command == 'init':
        initialize(args.output)
    elif args.command == 'bootstrap':
        bootstrap(args.state, args.output)
    elif args.command == 'enabled':
        config = feed.trust(args.platform)
        enabled = config['mac']['enabled'] if args.platform == 'mac' else bool(config['windows'])
        if not args.config_only:
            slot = state_info(args.state)['platforms'][args.platform]
            feed.require(enabled or not slot['enabled'], 'enabled_platform_missing_trust')
            if args.require_catalog:
                enabled = enabled and slot['enabled']
        print('true' if enabled else 'false')
    elif args.command == 'candidate': candidate(args.state, args.platform, args.output, args.catalog)
    elif args.command == 'merge': merge(args.state, args.candidate, args.output, args.revision)
    elif args.command == 'verify': verify_all(args.state)
    else: verify_public(args.state, args.platform)


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        code = str(error) if type(error) is ValueError and re.fullmatch('[a-z_0-9]+', str(error)) else 'site_operation_failed'
        raise SystemExit(code)
