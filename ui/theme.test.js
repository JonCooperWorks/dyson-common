import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest';
import { createThemeController, MODES } from './theme.js';

function stubMatchMedia(prefersLight) {
  window.matchMedia = vi.fn().mockImplementation((query) => ({
    matches: query.includes('light') ? prefersLight : !prefersLight,
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
}

beforeEach(() => {
  localStorage.clear();
  document.cookie = 'dyson-theme=; Path=/; Max-Age=0';
  document.documentElement.removeAttribute('data-theme');
  stubMatchMedia(false);
});

afterEach(() => {
  document.cookie = 'dyson-theme=; Path=/; Max-Age=0';
  document.documentElement.removeAttribute('data-theme');
});

describe('createThemeController', () => {
  test('ignores a malformed percent-encoded shared cookie instead of throwing URIError', () => {
    const ctrl = createThemeController({ storageKey: 'swarm-theme' });
    document.cookie = 'dyson-theme=%';
    expect(() => ctrl.getMode()).not.toThrow();
    expect(ctrl.getMode()).toBe('system');
    expect(ctrl.resolvedTheme()).toBe('dark');

    // A malformed cookie must fall back to localStorage when present.
    localStorage.setItem('swarm-theme', 'light');
    document.cookie = 'dyson-theme=%E0%A4%A';
    expect(() => ctrl.getMode()).not.toThrow();
    expect(ctrl.getMode()).toBe('light');
  });

  test('reads valid shared cookie values and prefers them over localStorage', () => {
    const ctrl = createThemeController({ storageKey: 'swarm-theme' });
    localStorage.setItem('swarm-theme', 'dark');
    for (const mode of MODES) {
      document.cookie = `dyson-theme=${mode}`;
      expect(ctrl.getMode()).toBe(mode);
    }
  });

  test('setMode and toggleTheme update DOM, cookie, and localStorage', () => {
    const ctrl = createThemeController({ storageKey: 'swarm-theme' });
    document.cookie = 'dyson-theme=%';
    expect(ctrl.toggleTheme()).toBe('light');
    expect(document.documentElement.getAttribute('data-theme')).toBe('light');
    expect(document.cookie).toContain('dyson-theme=light');
    expect(ctrl.setMode('system')).toBe('system');
    expect(document.documentElement.hasAttribute('data-theme')).toBe(false);
  });
});
