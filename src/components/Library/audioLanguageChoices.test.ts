import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { audioLanguageChoices } from './audioLanguageChoices';

const names = new Intl.DisplayNames(['en'], { type: 'language' });
const nameOf = (code: string) => names.of(code) ?? code;

describe('audio language choices', () => {
  it('offers a language once however it is spelled', () => {
    const choices = audioLanguageChoices(['tur', 'eng'], ['tr'], nameOf);
    assert.deepEqual(choices, [
      { name: 'Turkish', active: true, next: undefined },
      { name: 'English', active: false, next: ['tr', 'eng'] },
    ]);
  });

  it('takes away every spelling and keeps the other languages', () => {
    const [turkish] = audioLanguageChoices(
      ['tur'],
      ['tr', 'jpn', 'tur'],
      nameOf
    );
    assert.deepEqual(turkish.next, ['jpn']);
  });

  it('keeps a chosen language the library has none of', () => {
    const [korean] = audioLanguageChoices([], ['kor'], nameOf);
    assert.deepEqual(korean, { name: 'Korean', active: true, next: undefined });
  });

  it('keeps a region apart from its language', () => {
    const choices = audioLanguageChoices(['por', 'pt-BR'], ['por'], nameOf);
    assert.deepEqual(
      choices.map(({ active }) => active),
      [true, false]
    );
  });
});
