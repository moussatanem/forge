import { detectPlatform, type Platform } from './keymap';

export const PLATFORM: Platform = detectPlatform(navigator.userAgent);
export const IS_DEV: boolean = import.meta.env.DEV;
