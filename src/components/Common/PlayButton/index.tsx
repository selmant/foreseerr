import ButtonWithDropdown from '@app/components/Common/ButtonWithDropdown';
import type { PlayTarget } from '@app/context/foreseerrPlayer';
import { usePlayInApp } from '@app/context/foreseerrPlayer';
import defineMessages from '@app/utils/defineMessages';
import { useIntl } from 'react-intl';

const messages = defineMessages('components.Common.PlayButton', {
  playbackOptions: 'Playback and trailer options',
});

interface PlayButtonProps {
  links: PlayButtonLink[];
}

export interface PlayButtonLink {
  text: string;
  url: string;
  svg: React.ReactNode;
  native?: Omit<PlayTarget, 'fallbackUrl' | 'label'>;
}

const PlayButton = ({ links }: PlayButtonProps) => {
  const intl = useIntl();
  const play = usePlayInApp();
  if (!links || !links.length) {
    return null;
  }

  const renderLink = (link: PlayButtonLink) => {
    const onClick = link.native
      ? (event: React.MouseEvent<HTMLAnchorElement>) => {
          if (
            play({ ...link.native!, fallbackUrl: link.url, label: link.text })
          ) {
            event.preventDefault();
          }
        }
      : undefined;
    return { onClick };
  };

  return (
    <ButtonWithDropdown
      as="a"
      buttonType="ghost"
      dropdownLabel={intl.formatMessage(messages.playbackOptions)}
      text={
        <>
          {links[0].svg}
          <span>{links[0].text}</span>
        </>
      }
      href={links[0].url}
      target="_blank"
      {...renderLink(links[0])}
    >
      {links.length > 1 &&
        links.slice(1).map((link, i) => {
          return (
            <ButtonWithDropdown.Item
              key={`play-button-dropdown-item-${i}`}
              buttonType="ghost"
              className="min-h-11"
              href={link.url}
              target="_blank"
              {...renderLink(link)}
            >
              {link.svg}
              <span>{link.text}</span>
            </ButtonWithDropdown.Item>
          );
        })}
    </ButtonWithDropdown>
  );
};

export default PlayButton;
