"""Publish only visible Sparkle items, retaining qualified ZIPs outside site/."""
import xml.etree.ElementTree as ET

import feed

SPARKLE = 'http://www.andymatuschak.org/xml-namespaces/sparkle'
OINK = 'https://updates.oink.hachiwii.com/xml-namespaces/update'


def full_digest(slot, path):
    return slot.get('archives', {}).get(path, slot['files'].get(path))


def filtered_xml(raw, hidden):
    """Return unsigned XML only if filtering actually removes an item."""
    if not hidden:
        return None
    feed.require(len(raw) <= feed.MAX_FEED and b'<!DOCTYPE' not in raw and b'<!ENTITY' not in raw, 'appcast_xml')
    root = ET.fromstring(raw)
    changed = False
    for channel in root.findall('channel'):
        for item in channel.findall('item'):
            enclosure = item.find('enclosure')
            feed.require(enclosure is not None, 'appcast_package')
            version = item.findtext(f'{{{SPARKLE}}}version') or enclosure.get(f'{{{SPARKLE}}}version')
            feed.require(version and version.isdecimal(), 'appcast_build')
            if int(version) in hidden:
                channel.remove(item)
                changed = True
    if not changed:
        return None
    ET.register_namespace('sparkle', SPARKLE)
    ET.register_namespace('oink', OINK)
    return ET.tostring(root, encoding='utf-8', xml_declaration=True)


def publish(state, slot, sign_xml):
    hidden = feed.manual_check_builds()
    for public in (state / 'site/mac/v1').rglob('appcast.xml'):
        path = public.relative_to(state / 'site').as_posix()
        archive = state / 'records' / path
        raw = public.read_bytes()
        # A new stable publication supplies the complete signed history.
        # Renewal starts from the last public (possibly filtered) view.
        if slot['files'].get(path) == feed.digest(raw):
            if hidden == set(slot.get('manual_checks', [])):
                continue
            if path in slot.get('archives', {}):
                raw = archive.read_bytes()
                feed.require(feed.digest(raw) == full_digest(slot, path), 'appcast_archive')
        content = filtered_xml(raw, hidden)
        if content is not None or archive.exists():
            feed.write(archive, raw)
        if content is None:
            feed.write(public, raw)
        else:
            feed.write(public, content)
            sign_xml(public)
