<script>
  // scenes/settings/globalsettings.fxml + GlobalSettingsScene/BaseSettingsScene/LanguageSelector
  import './settings.css';
  import { app, t, back, saveSettings, startDrag, errorHandle, notify } from '../lib/app.svelte.js';
  import { call } from '../lib/backend.js';
  import { applyTheme, hexToRgb, hsb, fitAccent, fitBackground, fitText, fitLines, DEFAULTS } from '../lib/theme.js';
  import IconButton from '../components/IconButton.svelte';
  import { tooltip } from '../lib/tooltip.js';
  import { fxscroll } from '../lib/fxscroll.js';
  import Rich from '../lib/Rich.svelte';

  const s = app.settings;
  const OPTIONS = [
    ['prismvsync', 'prismVSync'],
    ['debugallclients', 'debugAllClients'],
    ['reduceeffects', 'reduceEffects'],
  ];
  const RAM = [4, 6, 8, 12];
  const COLORS = [
    ['accent', fitAccent],
    ['background', fitBackground],
    ['text', fitText],
    ['lines', fitLines],
  ];

  // ОЗУ - для текущего профиля (или первого), как addRamSectionUnsafe
  const ramProfile = $derived(app.selected || (app.profiles[0] && app.profiles[0].uuid));
  const ram = $derived((ramProfile && s.profiles && s.profiles[ramProfile] && s.profiles[ramProfile].ram) || 0);
  const ramTitle = $derived.by(() => {
    const p = (app.profiles || []).find(x => x.uuid === ramProfile);
    return (p && (p.title || p.name)) || ramProfile;
  });
  let openPicker = $state(null);
  let hex = $state('');
  let sysRam = $state(null);
  call('system_ram')
    .then(r => (sysRam = r))
    .catch(() => {});
  const toGb = mb => Math.round(mb / 1024);
  // авто - округляем до 0.5 ГБ
  const toGbHalf = mb => Math.round((mb / 1024) * 2) / 2;

  function toggle(key) {
    s[key] = !s[key];
    saveSettings();
  }
  function setRam(gb) {
    if (!ramProfile) return;
    s.profiles = s.profiles || {};
    s.profiles[ramProfile] = { ...(s.profiles[ramProfile] || {}), ram: gb * 1024 };
    saveSettings();
  }
  function setColor(key, value) {
    s.customColors = { ...(s.customColors || {}), [key]: value };
    applyTheme(s);
    saveSettings();
  }
  function resetColors() {
    s.customColors = {};
    applyTheme(s);
    saveSettings();
  }
  // палитра: 16 оттенков по кругу, подогнанных под роль цвета (buildColorPalettePopup)
  function palette(fit) {
    return Array.from({ length: 16 }, (_, i) => fit(hsb(i * 22.5, 1, 1)));
  }
  function applyHex(key, fit) {
    const rgb = hexToRgb(hex.startsWith('#') ? hex : '#' + hex);
    if (!rgb) return;
    setColor(key, fit(rgb));
    openPicker = null;
  }

  async function changeDir() {
    try {
      const dir = await call('updates_dir_pick');
      if (!dir) return;
      const r = await call('updates_dir_change', { path: dir });
      s.updatesDir = r;
    } catch (e) {
      errorHandle(e);
    }
  }
</script>

<svelte:window
  onmousedown={e => {
    if (!e.target.closest('.st-picker, .st-swatchBtn')) openPicker = null;
  }}
/>

<div class="st-layout bg-image" onmousedown={startDrag} role="presentation">
  <div class="st-header">
    <span class="st-back"><IconButton glyph="←" tip={t('scenes.serverinfo.backTooltip')} onclick={back} /></span>
    <span class="st-title">{t('scenes.settings.header')}</span>
    <div class="st-controls">
      <IconButton glyph="—" tip={t('scenes.servermenu.minimizeTooltip')} onclick={() => call('window_minimize')} />
      <IconButton glyph="✕" kind="exit" tip={t('scenes.servermenu.exitTooltip')} onclick={() => call('window_close')} />
    </div>
  </div>

  <div class="st-list">
    <div class="st-viewport scroll" use:fxscroll={{ right: -43, top: 94, bottom: 95, width: 12 }}>
      <div class="st-content">
        <div class="st-col">
          <div class="st-card">
            <span class="st-h">{t('scenes.settings.header.options')}</span>
            {#each OPTIONS as [lang, key]}
              <button type="button" role="switch" aria-checked={!!s[key]} class="st-row st-switch" onclick={() => toggle(key)}>
                <span class="st-texts">
                  <span class="st-lh">{t(`scenes.settings.properties.${lang}.name`, lang)}</span>
                  <span class="st-ld"><Rich text={t(`scenes.settings.properties.${lang}.description`, lang)} /></span>
                </span>
                <span class="st-track" class:on={s[key]}><span class="st-knob"></span></span>
              </button>
            {/each}
          </div>

          <div class="st-card">
            <span class="st-h">{t('scenes.settings.header.ram')}</span>
            {#if ramProfile}
              <span class="st-sub">{t('scenes.settings.ramFor').replace('{title}', ramTitle)}</span>
              <div class="st-segs">
                {#each [...RAM, 0] as gb}
                  {@const big = gb > 0 && sysRam?.total_mb && gb * 1024 > sysRam.total_mb - 2048}
                  <button type="button" class="st-seg" class:selected={ram === gb * 1024} aria-pressed={ram === gb * 1024} class:big use:tooltip={big ? t('scenes.settings.ramTooBig') : ''} onclick={() => setRam(gb)}>
                    {#if gb}
                      {gb} {t('scenes.settings.unit.gb')}
                    {:else}
                      <span>{t('scenes.settings.ramAuto')}</span>
                      {#if sysRam?.auto_mb != null}<span class="st-segSub">{toGbHalf(sysRam.auto_mb)} {t('scenes.settings.unit.gb')}</span>{/if}
                    {/if}
                  </button>
                {/each}
              </div>
              {#if ram > 0 && sysRam?.total_mb && ram > sysRam.total_mb - 2048}
                <span class="st-over">{t('scenes.settings.ramOver')}</span>
              {/if}
              {#if sysRam?.total_mb != null && sysRam?.auto_mb != null}
                <span class="st-hint">{t('scenes.settings.ramHint').replace('{total}', toGb(sysRam.total_mb)).replace('{auto}', toGbHalf(sysRam.auto_mb))}</span>
              {/if}
            {:else}
              <span class="st-sub">{t('scenes.settings.ramNoServer')}</span>
            {/if}
          </div>
        </div>

        <div class="st-col">
          <div class="st-card">
            <div class="st-head">
              <span class="st-h">{t('scenes.settings.header.colors')}</span>
              <button type="button" class="st-ghost" onclick={resetColors}>
                <svg class="st-ico" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M17.65 6.35A7.96 7.96 0 0 0 12 4a8 8 0 1 0 7.73 10h-2.08A6 6 0 1 1 12 6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z" /></svg>
                {t('scenes.settings.properties.resetcolors.name')}
              </button>
            </div>
            {#each COLORS as [key, fit]}
              {@const value = (s.customColors && s.customColors[key]) || DEFAULTS[key]}
              <div class="st-row">
                <div class="st-swatchWrap">
                  <button
                    type="button"
                    class="st-swatchBtn"
                    aria-label={t(`scenes.settings.properties.color.${key}.name`, key)}
                    aria-expanded={openPicker === key}
                    style="background:{value}"
                    onclick={() => {
                      openPicker = openPicker === key ? null : key;
                      hex = '';
                    }}
                  ></button>
                  {#if openPicker === key}
                    <div class="st-picker">
                      <div class="st-grid">
                        {#each palette(fit) as c}
                          <button
                            type="button"
                            class="st-cell"
                            style="background:{c}"
                            aria-label={c}
                            onclick={() => {
                              setColor(key, c);
                              openPicker = null;
                            }}
                          ></button>
                        {/each}
                      </div>
                      <input class="st-hex" placeholder="#RRGGBB" bind:value={hex} onkeydown={e => e.key === 'Enter' && applyHex(key, fit)} />
                    </div>
                  {/if}
                </div>
                <div class="st-texts">
                  <span class="st-lh">{t(`scenes.settings.properties.color.${key}.name`, key)}</span>
                  <span class="st-ld"><Rich text={t(`scenes.settings.properties.color.${key}.description`, '')} /></span>
                </div>
                <span class="st-hexVal">{value}</span>
              </div>
            {/each}
          </div>

          <div class="st-card">
            <span class="st-h">{t('scenes.settings.header.changeDirectory')}</span>
            <div class="st-folder">
              <button type="button" class="st-path" use:tooltip={s.updatesDir || app.updatesDir} onclick={() => call('open_path', { path: s.updatesDir || app.updatesDir })}>{s.updatesDir || app.updatesDir}</button>
              <button type="button" class="st-changeBtn" use:tooltip={t('scenes.settings.changedirTooltip')} onclick={changeDir} aria-label={t('scenes.settings.dirText')}>{t('scenes.settings.changeBtn')}</button>
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</div>
