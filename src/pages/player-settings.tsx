import Header from '@app/components/Common/Header';
import PageTitle from '@app/components/Common/PageTitle';
import PlayerSettings from '@app/components/PlayerSettings';
import { foreseerrPlayerHost } from '@app/context/foreseerrPlayer';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { useIntl } from 'react-intl';
import { Navigate } from 'react-router';

const messages = defineMessages('pages.playerSettings', {
  description: 'Customize subtitles, audio and video playback on this device.',
});

const PlayerSettingsPage = () => {
  const intl = useIntl();
  if (!foreseerrPlayerHost()) return <Navigate to="/" replace />;

  const title = intl.formatMessage(globalMessages.playerSettings);
  return (
    <div className="text-white">
      <PageTitle title={title} />
      <div className="mb-6">
        <Header subtext={intl.formatMessage(messages.description)}>
          {title}
        </Header>
      </div>
      <PlayerSettings />
    </div>
  );
};

export default PlayerSettingsPage;
