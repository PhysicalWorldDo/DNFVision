import { renderToStaticMarkup } from 'react-dom/server';
import { expect, test } from 'vitest';
import NpkExclusionList from './NpkExclusionList';
import type { NpkExclusionPreview } from '../api';

const preview: NpkExclusionPreview = {
  root: 'E:/materials', totalNpk: 3, defaultExcludedNpk: 1,
  partialExcludedNpk: 1, defaultExcludedImg: 5, selectedExclusions: [],
  defaultRules: { playerAvatar: true, playerWeapon: true, officialOnly: false },
  items: [
    { relativePath: 'avatar.NPK', officialNpk: false, imgTotal: 3, defaultExcludedImg: 3, defaultExcluded: true, defaultReasons: ['玩家时装'], avatarNpk: true, avatarExcludedImg: 3, weaponExcludedImg: 0, bothExcludedImg: 0, error: null },
    { relativePath: 'mixed.NPK', officialNpk: false, imgTotal: 7, defaultExcludedImg: 2, defaultExcluded: false, defaultReasons: ['玩家武器'], avatarNpk: false, avatarExcludedImg: 0, weaponExcludedImg: 2, bothExcludedImg: 0, error: null },
    { relativePath: 'extra.NPK', officialNpk: false, imgTotal: 4, defaultExcludedImg: 0, defaultExcluded: false, defaultReasons: [], avatarNpk: false, avatarExcludedImg: 0, weaponExcludedImg: 0, bothExcludedImg: 0, error: null },
  ],
};
const render = (plan: NpkExclusionPreview | null, selected: string[] = []) => renderToStaticMarkup(
  <NpkExclusionList preview={plan} selected={selected} rules={plan?.defaultRules || { playerAvatar: true, playerWeapon: true, officialOnly: true }} busy={false} loading={false} error="" dirty={selected.length > 0} canLoad onLoad={() => {}} onSelect={() => {}} onRulesChange={() => {}}/>,
);

test('default rules are visible before any resource scan', () => {
  const markup = render(null);
  expect(markup).toContain('玩家时装');
  expect(markup).toContain('玩家武器');
  expect(markup).toContain('保留怪物武器');
  expect(markup).toContain('读取 NPK 清单');
  expect(markup).toContain('不会删除原始文件');
  expect(markup).toMatch(/aria-label="仅训练官方 NPK"[^>]*checked=""/);
  expect(markup).toContain('sprite.NPK 和 sprite_*.NPK');
  expect(markup).toContain('文件名不分大小写');
});

test('actual default whole packages and partial IMG exclusions remain distinct', () => {
  const markup = render(preview, ['extra.NPK']);
  expect(markup).toContain('avatar.NPK');
  expect(markup).toContain('默认整包排除');
  expect(markup).toContain('默认排除 2 / 7 IMG，其余保留');
  expect(markup).toContain('自选整包排除');
  expect(markup).toMatch(/aria-label="排除 avatar.NPK"[^>]*disabled=""[^>]*checked=""/);
  expect(markup).toMatch(/aria-label="排除 extra.NPK"[^>]*checked=""/);
});

test('large NPK catalogues render a bounded page instead of every resource', () => {
  const items = Array.from({ length: 16531 }, (_, i) => ({ ...preview.items[2], relativePath: `resource-${i}.NPK` }));
  const markup = render({ ...preview, items, totalNpk: items.length });
  expect((markup.match(/aria-label="排除 resource-/g) || []).length).toBe(100);
  expect(markup).toContain('resource-99.NPK');
  expect(markup).not.toContain('resource-100.NPK');
  expect(markup).toContain('第 1 / 166 页');
});

test('default rule switches are independently cancellable and releasing defaults keeps manual exclusions', () => {
  const markup = render({ ...preview, defaultRules: { playerAvatar: false, playerWeapon: false, officialOnly: false } }, ['extra.NPK']);
  expect(markup).toMatch(/aria-label="排除玩家时装"/);
  expect(markup).toMatch(/aria-label="排除玩家武器"/);
  const avatar = markup.split('aria-label="排除 avatar.NPK"')[1].split('</label>')[0];
  expect(avatar).not.toContain('disabled=""');
  expect(avatar).not.toContain('checked=""');
  expect(avatar).toContain('保留建库');
  expect(avatar).not.toContain('默认规则：玩家时装');
  const custom = markup.split('aria-label="排除 extra.NPK"')[1].split('</label>')[0];
  expect(custom).toContain('checked=""');
  expect(custom).toContain('自选整包排除');
  expect(markup).toContain('默认规则共排除 0 个 IMG');
  expect(markup.split('aria-label="仅训练官方 NPK"')[1].split('/>')[0]).not.toContain('checked=""');
});

test('overlapping avatar and weapon matches are counted once and recompute from raw counts', () => {
  const item = { ...preview.items[1], imgTotal: 10, avatarExcludedImg: 6, weaponExcludedImg: 7, bothExcludedImg: 4, defaultReasons: ['玩家时装', '玩家武器'] };
  const both = render({ ...preview, items: [item] });
  const weapon = render({ ...preview, items: [item], defaultRules: { playerAvatar: false, playerWeapon: true, officialOnly: false } });
  expect(both).toContain('默认规则共排除 9 个 IMG');
  expect(both).toContain('默认排除 9 / 10 IMG，其余保留');
  expect(weapon).toContain('默认规则共排除 7 个 IMG');
  expect(weapon).not.toContain('默认规则：玩家时装');
});

test('official-only excludes whole custom packages without double counting and preserves manual choices when released', () => {
  const official = { ...preview.items[1], relativePath: 'SPRITE_MIXED.NPK', officialNpk: true, imgTotal: 10, avatarExcludedImg: 6, weaponExcludedImg: 7, bothExcludedImg: 4 };
  const custom = { ...preview.items[2], relativePath: 'custom.NPK', officialNpk: false, imgTotal: 8, avatarExcludedImg: 2, weaponExcludedImg: 3, bothExcludedImg: 1 };
  const plan = { ...preview, totalNpk: 2, items: [official, custom], defaultRules: { playerAvatar: true, playerWeapon: true, officialOnly: true } };
  const enabled = render(plan, ['custom.NPK']);
  expect(enabled).toContain('默认规则共排除 17 个 IMG');
  expect(enabled).toContain('默认排除 9 / 10 IMG，其余保留');
  const customEnabled = enabled.split('aria-label="排除 custom.NPK"')[1].split('</label>')[0];
  expect(customEnabled).toContain('disabled=""');
  expect(customEnabled).toContain('checked=""');
  expect(customEnabled).toContain('默认规则：非官方 NPK');
  expect(customEnabled).not.toContain('玩家时装');
  expect(customEnabled).not.toContain('玩家武器');

  const released = render({ ...plan, defaultRules: { ...plan.defaultRules, officialOnly: false } }, ['custom.NPK']);
  expect(released).toContain('默认规则共排除 13 个 IMG');
  const customReleased = released.split('aria-label="排除 custom.NPK"')[1].split('</label>')[0];
  expect(customReleased).not.toContain('disabled=""');
  expect(customReleased).toContain('checked=""');
  expect(customReleased).toContain('自选整包排除');
  expect(customReleased).not.toContain('非官方 NPK');
});
